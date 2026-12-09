//! Logitech HID++ 2.0 `0x8100` ONBOARD_PROFILES — Profile Format 7 (PRO X SUPERLIGHT 2 / HERO 2)。
//!
//! 実機ダンプ (`046D:C54D` / `PRO X 2` FW `32.05.B0029`) で全バイト位置と
//! CRC16-CCITT (255B = 253B + 2B BE CRC) の一致を確認済み。
//!
//! ## セクタ構造 (`sector_size = 255`)
//! - **Sector `0x0000` (Directory)**:
//!   スロット `i` (`0..5`): `[sector_hi, sector_lo, enabled (0x01/0x00), 0xFF]` × 5、
//!   残りは `0xFF`、末尾 `[253..255]` は BE CRC16-CCITT。
//! - **Sector `0x0001..=0x0005` (Profile 1..5)** / **`0x0101` (OOB 初期値)**:
//!   - `+0x00`: 無線ポーリングレート index (`0..=6` → `125, 250, 500, 1000, 2000, 4000, 8000` Hz)
//!   - `+0x01`: 有線ポーリングレート index (`0..=3` → `125, 250, 500, 1000` Hz)
//!   - `+0x02`: 既定 DPI ステージ index (`0..=4`)
//!   - `+0x03`: DPI シフト対象ステージ index (`0..=4`)
//!   - `+0x04..+0x1D` (`5 × 5B`): DPI ステージ 0..4
//!     `[dpi_x_lo, dpi_x_hi, dpi_y_lo, dpi_y_hi, lod]` (`dpi_x == 0` は無効ステージ、`lod` = 1:低/2:中/3:高)
//!   - `+0x2C..+0x2E`: 浅いスリープ秒数 (`u16_le`, 既定 60s)
//!   - `+0x2E..+0x30`: 深いスリープ秒数 (`u16_le`, 既定 300s = 5分)
//!   - `+0x30..+0x44` (`5 × 4B`): 物理ボタン 0..4 (左, 右, 中, 戻る, 進む)
//!   - `+0xFD..+0xFF`: BE CRC16-CCITT

use crate::logitech::hidpp::crc16_ccitt;
use devhub_core::model::*;

pub const SECTOR_SIZE: usize = 255;
pub const PAYLOAD_SIZE: usize = 253;
pub const PROFILE_COUNT: usize = 5;
pub const BUTTON_COUNT: usize = 5;
pub const DPI_STAGE_COUNT: usize = 5;

pub const SECTOR_DIRECTORY: u16 = 0x0000;
pub const SECTOR_OOB_PROFILE: u16 = 0x0101;

/// レートインデックス (0..=6) ↔ Hz。
pub const REPORT_RATES_HZ: [i64; 7] = [125, 250, 500, 1000, 2000, 4000, 8000];

pub fn rate_idx_to_hz(idx: u8) -> i64 {
    REPORT_RATES_HZ.get(idx as usize).copied().unwrap_or(1000)
}

pub fn hz_to_rate_idx(hz: i64) -> Option<u8> {
    REPORT_RATES_HZ
        .iter()
        .position(|&v| v == hz)
        .map(|i| i as u8)
}

/// 実機 `0x2202 fn 2` で確認した HERO 2 センサーの許容 DPI 刻みに丸める (100..=44000)。
pub fn snap_hero2_dpi(dpi: u32) -> u32 {
    let d = dpi.clamp(100, 44000);
    let (base, step) = match d {
        100..=200 => (100, 1),
        201..=500 => (200, 2),
        501..=1000 => (500, 5),
        1001..=2000 => (1000, 10),
        2001..=5000 => (2000, 20),
        5001..=10000 => (5000, 50),
        10001..=20000 => (10000, 100),
        20001..=32000 => (20000, 125),
        _ => (32000, 200),
    };
    let offset = d - base;
    let snapped = base + ((offset + step / 2) / step) * step;
    snapped.clamp(100, 44000)
}

/// 既定ステージ値 (無効ステージを UI 上で編集可能にするためのプレースホルダ)。
const DEFAULT_STAGE_DPIS: [u32; DPI_STAGE_COUNT] = [800, 1200, 1600, 2400, 3200];

/// Profile Format 7 の 255B 生セクタラッパー。未知領域をそのまま保持する。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileSector {
    pub raw: [u8; SECTOR_SIZE],
}

impl ProfileSector {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < SECTOR_SIZE {
            return None;
        }
        let mut raw = [0xFFu8; SECTOR_SIZE];
        raw.copy_from_slice(&bytes[..SECTOR_SIZE]);
        Some(Self { raw })
    }

    pub fn verify_crc(&self) -> bool {
        let expected = crc16_ccitt(&self.raw[..PAYLOAD_SIZE]);
        let stored = u16::from_be_bytes([self.raw[253], self.raw[254]]);
        expected == stored
    }

    pub fn update_crc(&mut self) -> u16 {
        let c = crc16_ccitt(&self.raw[..PAYLOAD_SIZE]);
        self.raw[253..255].copy_from_slice(&c.to_be_bytes());
        c
    }

    pub fn wireless_rate_hz(&self) -> i64 {
        rate_idx_to_hz(self.raw[0])
    }

    pub fn set_wireless_rate_hz(&mut self, hz: i64) -> bool {
        if let Some(idx) = hz_to_rate_idx(hz) {
            self.raw[0] = idx;
            true
        } else {
            false
        }
    }

    pub fn wired_rate_hz(&self) -> i64 {
        rate_idx_to_hz(self.raw[1])
    }

    pub fn set_wired_rate_hz(&mut self, hz: i64) -> bool {
        if let Some(idx) = hz_to_rate_idx(hz) {
            if idx <= 3 {
                self.raw[1] = idx;
                return true;
            }
        }
        false
    }

    pub fn default_dpi_index(&self) -> usize {
        (self.raw[2] as usize).min(DPI_STAGE_COUNT - 1)
    }

    pub fn set_default_dpi_index(&mut self, idx: usize) {
        self.raw[2] = idx.min(DPI_STAGE_COUNT - 1) as u8;
    }

    pub fn lod(&self) -> i64 {
        let active = self.default_dpi_index();
        let v = self.raw[0x04 + active * 5 + 4];
        if (1..=3).contains(&v) {
            v as i64
        } else {
            2
        }
    }

    pub fn set_lod(&mut self, lod: u8) {
        let v = lod.clamp(1, 3);
        for i in 0..DPI_STAGE_COUNT {
            self.raw[0x04 + i * 5 + 4] = v;
        }
    }

    pub fn dpi_stages(&self) -> Vec<DpiStage> {
        let mut out = Vec::with_capacity(DPI_STAGE_COUNT);
        for (i, &fallback) in DEFAULT_STAGE_DPIS.iter().enumerate() {
            let base = 0x04 + i * 5;
            let x = u16::from_le_bytes([self.raw[base], self.raw[base + 1]]) as u32;
            let y = u16::from_le_bytes([self.raw[base + 2], self.raw[base + 3]]) as u32;
            if x == 0 {
                out.push(DpiStage {
                    x: fallback,
                    y: None,
                    color: Rgb::default(),
                    enabled: false,
                });
            } else {
                let y_opt = (y != 0 && y != x).then_some(y);
                out.push(DpiStage {
                    x,
                    y: y_opt,
                    color: Rgb::default(),
                    enabled: true,
                });
            }
        }
        out
    }

    pub fn set_dpi_stages(&mut self, stages: &[DpiStage], active: usize) {
        let current_lod = self.lod() as u8;
        for i in 0..DPI_STAGE_COUNT {
            let base = 0x04 + i * 5;
            if let Some(st) = stages.get(i) {
                if st.enabled {
                    let x = snap_hero2_dpi(st.x) as u16;
                    let y = snap_hero2_dpi(st.y.unwrap_or(st.x)) as u16;
                    self.raw[base..base + 2].copy_from_slice(&x.to_le_bytes());
                    self.raw[base + 2..base + 4].copy_from_slice(&y.to_le_bytes());
                } else {
                    self.raw[base..base + 4].copy_from_slice(&[0, 0, 0, 0]);
                }
            } else {
                self.raw[base..base + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
            if !(1..=3).contains(&self.raw[base + 4]) {
                self.raw[base + 4] = current_lod;
            }
        }
        self.set_default_dpi_index(active);
    }

    pub fn deep_sleep_min(&self) -> f32 {
        let secs = u16::from_le_bytes([self.raw[0x2E], self.raw[0x2F]]);
        let mins = (secs as f32 / 60.0).round().clamp(1.0, 30.0);
        if secs == 0 {
            5.0
        } else {
            mins
        }
    }

    pub fn set_deep_sleep_min(&mut self, min: f32) {
        let deep_secs = (min.round().clamp(1.0, 30.0) as u16) * 60;
        let shallow_secs = deep_secs.min(60);
        self.raw[0x2C..0x2E].copy_from_slice(&shallow_secs.to_le_bytes());
        self.raw[0x2E..0x30].copy_from_slice(&deep_secs.to_le_bytes());
    }

    pub fn buttons(&self) -> Vec<ButtonAction> {
        let mut out = Vec::with_capacity(BUTTON_COUNT);
        for i in 0..BUTTON_COUNT {
            let base = 0x30 + i * 4;
            let b = [
                self.raw[base],
                self.raw[base + 1],
                self.raw[base + 2],
                self.raw[base + 3],
            ];
            out.push(decode_button(b));
        }
        out
    }

    pub fn set_button(&mut self, slot: usize, action: &ButtonAction) -> bool {
        if slot >= BUTTON_COUNT {
            return false;
        }
        let enc = encode_button(action);
        let base = 0x30 + slot * 4;
        self.raw[base..base + 4].copy_from_slice(&enc);
        true
    }
}

/// Directory セクタ (`0x0000`) の操作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectorySector {
    pub raw: [u8; SECTOR_SIZE],
}

impl DirectorySector {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < SECTOR_SIZE {
            return None;
        }
        let mut raw = [0xFFu8; SECTOR_SIZE];
        raw.copy_from_slice(&bytes[..SECTOR_SIZE]);
        Some(Self { raw })
    }

    pub fn is_enabled(&self, profile_idx: usize) -> bool {
        if profile_idx >= PROFILE_COUNT {
            return false;
        }
        self.raw[profile_idx * 4 + 2] == 0x01
    }

    /// 指定プロファイルスロット (`0..5`) のセクタ番号 (通常 `profile_idx + 1`)。
    pub fn sector_for(&self, profile_idx: usize) -> u16 {
        if profile_idx >= PROFILE_COUNT {
            return 1;
        }
        let base = profile_idx * 4;
        let sec = u16::from_be_bytes([self.raw[base], self.raw[base + 1]]);
        if sec == 0 || sec == 0xFFFF {
            (profile_idx + 1) as u16
        } else {
            sec
        }
    }

    /// 指定スロットを有効化し CRC を更新する。変更があれば `true`。
    pub fn ensure_enabled(&mut self, profile_idx: usize) -> bool {
        if profile_idx >= PROFILE_COUNT {
            return false;
        }
        let base = profile_idx * 4;
        let expected_sec = (profile_idx + 1) as u16;
        let cur_sec = u16::from_be_bytes([self.raw[base], self.raw[base + 1]]);
        let mut changed = false;
        if cur_sec == 0 || cur_sec == 0xFFFF {
            self.raw[base..base + 2].copy_from_slice(&expected_sec.to_be_bytes());
            changed = true;
        }
        if self.raw[base + 2] != 0x01 {
            self.raw[base + 2] = 0x01;
            self.raw[base + 3] = 0xFF;
            changed = true;
        }
        if changed {
            let c = crc16_ccitt(&self.raw[..PAYLOAD_SIZE]);
            self.raw[253..255].copy_from_slice(&c.to_be_bytes());
        }
        changed
    }
}

/// Logitech HID++ 2.0 オンボードボタン 4 バイト表現 → `ButtonAction`。
pub fn decode_button(b: [u8; 4]) -> ButtonAction {
    match b {
        [0x80, 0x00, 0x00, 0x00] | [0x00, 0x00, 0x00, 0x00] | [0xFF, 0xFF, 0xFF, 0xFF] => {
            ButtonAction::Disabled
        }
        [0x80, 0x01, hi, lo] => {
            let mask = u16::from_be_bytes([hi, lo]);
            match mask {
                0x0001 => ButtonAction::Mouse(MouseFn::Left),
                0x0002 => ButtonAction::Mouse(MouseFn::Right),
                0x0004 => ButtonAction::Mouse(MouseFn::Middle),
                0x0008 => ButtonAction::Mouse(MouseFn::Back),
                0x0010 => ButtonAction::Mouse(MouseFn::Forward),
                _ => ButtonAction::Unsupported {
                    ty: b[0],
                    params: b[1..].to_vec(),
                },
            }
        }
        [0x80, 0x02, mods, usage] => ButtonAction::Key(KeyStroke {
            mods,
            usage: usage as u16,
        }),
        [0x80, 0x03, hi, lo] => {
            let code = u16::from_be_bytes([hi, lo]);
            if let Some(m) = consumer_to_media(code) {
                ButtonAction::Media(m)
            } else {
                ButtonAction::Unsupported {
                    ty: b[0],
                    params: b[1..].to_vec(),
                }
            }
        }
        [0x90, sp, 0x00, 0x00] => match sp {
            0x01 => ButtonAction::Mouse(MouseFn::ScrollLeft),
            0x02 => ButtonAction::Mouse(MouseFn::ScrollRight),
            0x03 => ButtonAction::Dpi(DpiFn::Up),
            0x04 => ButtonAction::Dpi(DpiFn::Down),
            0x05 => ButtonAction::Dpi(DpiFn::Cycle),
            0x07 => ButtonAction::Dpi(DpiFn::Shift(800)),
            0x08 => ButtonAction::ProfileCycle,
            _ => ButtonAction::Unsupported {
                ty: b[0],
                params: b[1..].to_vec(),
            },
        },
        _ => ButtonAction::Unsupported {
            ty: b[0],
            params: b[1..].to_vec(),
        },
    }
}

/// `ButtonAction` → Logitech HID++ 2.0 オンボードボタン 4 バイト表現。
pub fn encode_button(action: &ButtonAction) -> [u8; 4] {
    match action {
        ButtonAction::Disabled => [0x80, 0x00, 0x00, 0x00],
        ButtonAction::Mouse(m) => match m {
            MouseFn::Left => [0x80, 0x01, 0x00, 0x01],
            MouseFn::Right => [0x80, 0x01, 0x00, 0x02],
            MouseFn::Middle => [0x80, 0x01, 0x00, 0x04],
            MouseFn::Back => [0x80, 0x01, 0x00, 0x08],
            MouseFn::Forward => [0x80, 0x01, 0x00, 0x10],
            MouseFn::ScrollLeft => [0x90, 0x01, 0x00, 0x00],
            MouseFn::ScrollRight => [0x90, 0x02, 0x00, 0x00],
            _ => [0x80, 0x00, 0x00, 0x00],
        },
        ButtonAction::Key(ks) => [0x80, 0x02, ks.mods, (ks.usage & 0xFF) as u8],
        ButtonAction::Media(m) => {
            let [hi, lo] = media_to_consumer(*m).to_be_bytes();
            [0x80, 0x03, hi, lo]
        }
        ButtonAction::Dpi(d) => match d {
            DpiFn::Up => [0x90, 0x03, 0x00, 0x00],
            DpiFn::Down => [0x90, 0x04, 0x00, 0x00],
            DpiFn::Cycle => [0x90, 0x05, 0x00, 0x00],
            DpiFn::Shift(_) => [0x90, 0x07, 0x00, 0x00],
        },
        ButtonAction::ProfileCycle => [0x90, 0x08, 0x00, 0x00],
        ButtonAction::Unsupported { ty, params } => {
            let mut out = [*ty, 0, 0, 0];
            for (i, &p) in params.iter().take(3).enumerate() {
                out[i + 1] = p;
            }
            out
        }
        _ => [0x80, 0x00, 0x00, 0x00],
    }
}

fn media_to_consumer(m: MediaFn) -> u16 {
    match m {
        MediaFn::PlayPause => 0x00CD,
        MediaFn::Stop => 0x00B7,
        MediaFn::Next => 0x00B5,
        MediaFn::Prev => 0x00B6,
        MediaFn::VolumeUp => 0x00E9,
        MediaFn::VolumeDown => 0x00EA,
        MediaFn::Mute => 0x00E2,
        MediaFn::Calculator => 0x0192,
        MediaFn::MyComputer => 0x0194,
        MediaFn::Browser => 0x0223,
        MediaFn::Mail => 0x018A,
        MediaFn::BrightnessUp => 0x006F,
        MediaFn::BrightnessDown => 0x0070,
        MediaFn::Refresh => 0x0227,
    }
}

fn consumer_to_media(code: u16) -> Option<MediaFn> {
    Some(match code {
        0x00CD => MediaFn::PlayPause,
        0x00B7 => MediaFn::Stop,
        0x00B5 => MediaFn::Next,
        0x00B6 => MediaFn::Prev,
        0x00E9 => MediaFn::VolumeUp,
        0x00EA => MediaFn::VolumeDown,
        0x00E2 => MediaFn::Mute,
        0x0192 => MediaFn::Calculator,
        0x0194 => MediaFn::MyComputer,
        0x0223 => MediaFn::Browser,
        0x018A => MediaFn::Mail,
        0x006F => MediaFn::BrightnessUp,
        0x0070 => MediaFn::BrightnessDown,
        0x0227 => MediaFn::Refresh,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 実機 PRO X 2 (046D:C54D) Sector 0x0001 ダンプ (CRC = 0x84DB)。
    fn fixture_pro_x_2_sector1() -> ProfileSector {
        let mut raw = [0xFFu8; SECTOR_SIZE];
        let head: [u8; 68] = [
            0x03, 0x03, 0x00, 0x00, 0x20, 0x03, 0x20, 0x03, 0x02, 0xb0, 0x04, 0xb0, 0x04, 0x02,
            0x40, 0x06, 0x40, 0x06, 0x02, 0x60, 0x09, 0x60, 0x09, 0x02, 0x80, 0x0c, 0x80, 0x0c,
            0x02, 0x00, 0x00, 0x00, 0x00, 0xff, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0x3c, 0x00, 0x2c, 0x01, 0x80, 0x01, 0x00, 0x01, 0x80, 0x01, 0x00, 0x02,
            0x80, 0x01, 0x00, 0x04, 0x80, 0x01, 0x00, 0x08, 0x80, 0x01, 0x00, 0x10,
        ];
        raw[..head.len()].copy_from_slice(&head);
        let tail: [u8; 47] = [
            0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1f, 0x40, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x1f, 0x40, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x1f, 0x40, 0x32, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1f, 0x40, 0x32,
            0x00, 0x00, 0x03, 0x84, 0xdb,
        ];
        raw[0xD0..0xFF].copy_from_slice(&tail);
        ProfileSector { raw }
    }

    #[test]
    fn decode_real_pro_x_2_sector1() {
        let p = fixture_pro_x_2_sector1();
        assert!(p.verify_crc());
        assert_eq!(p.wireless_rate_hz(), 1000);
        assert_eq!(p.wired_rate_hz(), 1000);
        assert_eq!(p.default_dpi_index(), 0);
        assert_eq!(p.lod(), 2);
        assert_eq!(p.deep_sleep_min(), 5.0);

        let stages = p.dpi_stages();
        assert_eq!(stages.len(), 5);
        assert_eq!(stages[0].x, 800);
        assert_eq!(stages[1].x, 1200);
        assert_eq!(stages[2].x, 1600);
        assert_eq!(stages[3].x, 2400);
        assert_eq!(stages[4].x, 3200);
        assert!(stages.iter().all(|s| s.enabled && s.y.is_none()));

        let btns = p.buttons();
        assert_eq!(
            btns,
            vec![
                ButtonAction::Mouse(MouseFn::Left),
                ButtonAction::Mouse(MouseFn::Right),
                ButtonAction::Mouse(MouseFn::Middle),
                ButtonAction::Mouse(MouseFn::Back),
                ButtonAction::Mouse(MouseFn::Forward),
            ]
        );
    }

    #[test]
    fn roundtrip_profile_edits_and_crc() {
        let mut p = fixture_pro_x_2_sector1();
        assert!(p.set_wireless_rate_hz(4000));
        assert!(p.set_wired_rate_hz(500));
        p.set_lod(1);
        p.set_deep_sleep_min(10.0);
        p.set_dpi_stages(
            &[
                DpiStage {
                    x: 800,
                    y: Some(600),
                    color: Rgb::default(),
                    enabled: true,
                },
                DpiStage {
                    x: 1600,
                    y: None,
                    color: Rgb::default(),
                    enabled: true,
                },
                DpiStage {
                    x: 3200,
                    y: None,
                    color: Rgb::default(),
                    enabled: false,
                },
            ],
            1,
        );
        p.set_button(4, &ButtonAction::Dpi(DpiFn::Cycle));
        p.set_button(
            3,
            &ButtonAction::Key(KeyStroke {
                mods: mods::LCTRL,
                usage: 0x06,
            }),
        );
        p.update_crc();
        assert!(p.verify_crc());
        assert_eq!(p.wireless_rate_hz(), 4000);
        assert_eq!(p.wired_rate_hz(), 500);
        assert_eq!(p.lod(), 1);
        assert_eq!(p.deep_sleep_min(), 10.0);
        assert_eq!(p.default_dpi_index(), 1);
        let st = p.dpi_stages();
        assert_eq!(st[0].x, 800);
        assert_eq!(st[0].y, Some(600));
        assert!(st[0].enabled);
        assert_eq!(st[1].x, 1600);
        assert!(!st[2].enabled);
        assert_eq!(p.buttons()[4], ButtonAction::Dpi(DpiFn::Cycle));
        assert_eq!(
            p.buttons()[3],
            ButtonAction::Key(KeyStroke {
                mods: mods::LCTRL,
                usage: 0x06
            })
        );
    }

    #[test]
    fn hero2_dpi_snapping() {
        assert_eq!(snap_hero2_dpi(50), 100);
        assert_eq!(snap_hero2_dpi(153), 153);
        assert_eq!(snap_hero2_dpi(401), 402);
        assert_eq!(snap_hero2_dpi(802), 800);
        assert_eq!(snap_hero2_dpi(803), 805);
        assert_eq!(snap_hero2_dpi(1600), 1600);
        assert_eq!(snap_hero2_dpi(44000), 44000);
        assert_eq!(snap_hero2_dpi(50000), 44000);
    }
}
