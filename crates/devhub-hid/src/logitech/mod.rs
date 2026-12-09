//! Logitech / Logicool HID++ 2.0 マウスドライバ (PRO X SUPERLIGHT 2 実機検証)。
//!
//! - 対象: PRO X SUPERLIGHT 2 — LIGHTSPEED Receiver (`046D:C54D`, WPID `0x40A9`) /
//!   有線直結 (`046D:C09B`)。
//! - 通信チャネル:
//!   - `UP=0xFF00, U=0x0002` (20B Long Report `0x11`): 全 HID++ 2.0 機能。
//!   - `UP=0xFF00, U=0x0001` (7B Short Report `0x10`): レシーバー FW (`0xF1`) 読み出し、
//!     無線接続/休眠復帰通知 (`0x41`) のバックグラウンド監視。
//! - 設定の永続化:
//!   `0x8100` ONBOARD_PROFILES (Profile Format 7, 255B セクタ + BE CRC16-CCITT) に
//!   直接読み書きし、オンボードモード (`0x01`) で即時適用＋フラッシュ永続化する。
//!   Logicool G HUB なしで PC 再起動・スリープ復帰後も全設定が保持される。

pub mod hidpp;
pub mod onboard;

use crate::logitech::hidpp::{
    crc16_ccitt, discover_features, feat, open_short_channel, ping, read_device_name, read_fw_info,
    read_receiver_firmware, request_long, FeatureEntry, HidppErr, REPORT_SHORT,
};
use crate::logitech::onboard::{
    DirectorySector, ProfileSector, BUTTON_COUNT, PROFILE_COUNT, REPORT_RATES_HZ,
    SECTOR_DIRECTORY, SECTOR_OOB_PROFILE, SECTOR_SIZE,
};
use devhub_core::backend::*;
use devhub_core::model::*;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 通信タイムアウト (通常コマンド)。
const REQ_TIMEOUT: Duration = Duration::from_millis(450);
/// フラッシュ消去・確定 (memoryWriteEnd 等) のタイムアウト。
const FLASH_TIMEOUT: Duration = Duration::from_millis(1200);

type DetectedMap = Arc<Mutex<HashMap<String, (String, String)>>>;
type EventCb = Arc<dyn Fn(HubEvent) + Send + Sync>;

/// プローブ済みセッション状態 (休眠中は未確立のまま、覚醒後に埋める)。
#[derive(Default)]
struct Session {
    probed: bool,
    dev_idx: u8,
    features: HashMap<u16, FeatureEntry>,
    /// `0x8061` で取得した対応ポーリングレート bitmask (wired, wireless)。
    wired_rate_mask: u16,
    wireless_rate_mask: u16,
}

pub struct LogitechDriver {
    dev: Mutex<hidapi::HidDevice>,
    info: Mutex<DeviceInfo>,
    caps: Mutex<Capabilities>,
    session: Mutex<Session>,
    events: Option<EventCb>,
    detected: DetectedMap,
    stop: Arc<AtomicBool>,
}

pub fn open(
    dev: hidapi::HidDevice,
    mut info: DeviceInfo,
    events: Option<EventCb>,
    detected: DetectedMap,
) -> HubResult<LogitechDriver> {
    dev.set_blocking_mode(false).ok();

    // ドングル経由ならレシーバー自身の FW を先に取得 (マウス休眠中でも読める)。
    if info.transport == Transport::Wireless24G {
        info.dongle_firmware = read_receiver_firmware(info.vid, info.pid, info.serial.as_deref());
    }

    let stop = Arc::new(AtomicBool::new(false));
    let drv = LogitechDriver {
        dev: Mutex::new(dev),
        info: Mutex::new(info.clone()),
        caps: Mutex::new(build_caps(0x000F, 0x007F)),
        session: Mutex::new(Session {
            probed: false,
            dev_idx: if info.transport == Transport::Wired {
                0xFF
            } else {
                0x01
            },
            features: HashMap::new(),
            wired_rate_mask: 0x000F,
            wireless_rate_mask: 0x007F,
        }),
        events: events.clone(),
        detected,
        stop: stop.clone(),
    };

    // 初回プローブ。マウスが無線スリープ中でもエラーにせず asleep=true で開く。
    let _ = drv.probe_if_needed();

    // 無線レシーバー時は Short Report (UP=FF00/U=0001) で接続・覚醒イベントを常時監視。
    if info.transport == Transport::Wireless24G {
        if let Some(ev) = events {
            spawn_short_monitor(info, ev, stop);
        }
    }

    Ok(drv)
}

impl Drop for LogitechDriver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Short Report (`0x10`, `UP=0xFF00, U=0x0001`) で無線接続/覚醒通知 (`sub_id = 0x41`) を監視。
fn spawn_short_monitor(info: DeviceInfo, ev: EventCb, stop: Arc<AtomicBool>) {
    let (vid, pid, serial, id) = (info.vid, info.pid, info.serial.clone(), info.id.clone());
    std::thread::Builder::new()
        .name("devhub-logi-mon".into())
        .spawn(move || {
            let Some(sdev) = open_short_channel(vid, pid, serial.as_deref()) else {
                return;
            };
            let mut buf = [0u8; 16];
            while !stop.load(Ordering::Relaxed) {
                match sdev.read_timeout(&mut buf, 250) {
                    Ok(n) if n >= 5 && buf[0] == REPORT_SHORT => {
                        // sub_id 0x41 = Device Connection notification:
                        // byte[4] bit6 (0x40): 0 = link established (awake), 1 = link lost (asleep)
                        if buf[2] == 0x41 {
                            let link_lost = (buf[4] & 0x40) != 0;
                            if !link_lost {
                                ev(HubEvent::StateChanged(id.clone()));
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        })
        .ok();
}

/// Capabilities の構築。実機の `0x8061` ビットマスクからポーリング選択肢を生成する。
fn build_caps(wired_mask: u16, wireless_mask: u16) -> Capabilities {
    let rate_opts = |mask: u16, fallback: u16| -> Vec<ChoiceOpt> {
        let m = if mask == 0 { fallback } else { mask };
        REPORT_RATES_HZ
            .iter()
            .enumerate()
            .filter(|(i, _)| (m & (1u16 << i)) != 0)
            .map(|(_, &hz)| ChoiceOpt::new(hz, format!("{hz} Hz")))
            .collect()
    };

    let settings = vec![
        SettingSpec::choice(
            "polling_wireless",
            section::PERFORMANCE,
            "無線ポーリングレート",
            rate_opts(wireless_mask, 0x007F),
        )
        .help("LIGHTSPEED 無線接続時のレポートレート (最大 8000 Hz)"),
        SettingSpec::choice(
            "polling_wired",
            section::PERFORMANCE,
            "有線ポーリングレート",
            rate_opts(wired_mask, 0x000F),
        )
        .help("USB ケーブル直結時のレポートレート (最大 1000 Hz)"),
        SettingSpec::choice(
            "lod",
            section::SENSOR,
            "リフトオフディスタンス (LOD)",
            vec![
                ChoiceOpt::new(1, "低 (Low)"),
                ChoiceOpt::new(2, "中 (Medium)"),
                ChoiceOpt::new(3, "高 (High)"),
            ],
        )
        .help("HERO 2 センサーの持ち上げ検知高さ"),
        SettingSpec::slider("sleep_min", section::POWER, "スリープ時間", 1.0, 30.0, 1.0, "分")
            .help("無操作時に省電力スリープへ移行するまでの時間"),
        SettingSpec::toggle("onboard_mode", section::SYSTEM, "オンボードメモリモード")
            .help("ON でマウス本体メモリに全設定を保持 (G HUB なしで動作)"),
    ];

    let actions = vec![ActionSpec::new(
        "reset_profile",
        section::SYSTEM,
        "現在のプロファイルを初期化",
    )
    .help("工場出荷時の既定プロファイル (OOB セクタ 0x0101) で上書きします")
    .danger("現在のオンボードプロファイルを工場出荷状態に戻しますか？")];

    let mouse = MouseCaps {
        dpi_min: 100,
        dpi_max: 44000,
        dpi_step: 50,
        min_stages: 1,
        max_stages: 5,
        xy_split: true,
        stage_colors: false,
        stage_toggle: true,
        buttons: vec![
            ButtonSlot {
                name: "左ボタン".into(),
            },
            ButtonSlot {
                name: "右ボタン".into(),
            },
            ButtonSlot {
                name: "中ボタン".into(),
            },
            ButtonSlot {
                name: "サイド戻る (G4)".into(),
            },
            ButtonSlot {
                name: "サイド進む (G5)".into(),
            },
        ],
        button_kinds: vec![
            ButtonActionKind::Disabled,
            ButtonActionKind::Mouse,
            ButtonActionKind::Dpi,
            ButtonActionKind::Key,
            ButtonActionKind::Media,
            ButtonActionKind::ProfileCycle,
        ],
        require_left_click: true,
        macros: None,
        live_buttons: vec![],
        adaptive_dpi: None,
    };

    Capabilities {
        settings,
        actions,
        profiles: Some(ProfileCaps {
            count: PROFILE_COUNT as u8,
            renamable: false,
        }),
        mouse: Some(mouse),
        keyboard: None,
        lighting: vec![],
        battery: true,
        peq: None,
        firmware_feed: None,
    }
}

/// 製品名正規化 (`0x0005` の短い名前 + `model_id` から見やすい名称へ)。
fn friendly_model_name(raw_name: &str, model_id: &[u8; 6]) -> (String, String) {
    let wpid = u16::from_be_bytes([model_id[0], model_id[1]]);
    let upid = u16::from_be_bytes([model_id[2], model_id[3]]);
    if wpid == 0x40A9 || upid == 0xC09B || raw_name == "PRO X 2" {
        return ("PRO X SUPERLIGHT 2".into(), "pro-x-2".into());
    }
    let clean = raw_name.trim();
    if clean.is_empty() {
        ("Logitech マウス".into(), "logitech-hidpp".into())
    } else {
        (clean.to_string(), clean.to_lowercase().replace(' ', "-"))
    }
}

impl LogitechDriver {
    fn emit_info(&self, info: DeviceInfo) {
        if let Some(ev) = &self.events {
            ev(HubEvent::Info(info.id.clone(), Box::new(info)));
        }
    }

    fn set_asleep(&self, asleep: bool) {
        let mut i = self.info.lock().unwrap_or_else(|p| p.into_inner());
        if i.transport != Transport::Wireless24G || i.asleep == asleep {
            return;
        }
        i.asleep = asleep;
        let cloned = i.clone();
        drop(i);
        self.emit_info(cloned);
    }

    /// デバイスの feature table・FW・名称・レート上限を 1 度だけ解決する。
    fn probe_if_needed(&self) -> HubResult<()> {
        if self.session.lock().unwrap_or_else(|p| p.into_inner()).probed {
            return Ok(());
        }
        let transport = self.info.lock().unwrap_or_else(|p| p.into_inner()).transport;
        let candidates: &[u8] = if transport == Transport::Wired {
            &[0xFF, 0x01]
        } else {
            &[0x01, 0x02, 0x03, 0x04, 0x05, 0x06]
        };

        let dev = self.dev.lock().unwrap_or_else(|p| p.into_inner());
        let mut found_idx = None;
        for &idx in candidates {
            if ping(&dev, idx).is_ok() {
                found_idx = Some(idx);
                break;
            }
        }
        let Some(dev_idx) = found_idx else {
            drop(dev);
            self.set_asleep(true);
            return Err(HubError::Disconnected);
        };

        let features = discover_features(&dev, dev_idx).map_err(|e| {
            if e == HidppErr::Asleep {
                self.set_asleep(true);
            }
            e.into_hub("discover_features")
        })?;

        let raw_name = features
            .get(&feat::DEVICE_NAME)
            .and_then(|f| read_device_name(&dev, dev_idx, f.index).ok())
            .unwrap_or_default();
        let fw_info = features
            .get(&feat::FW_INFO)
            .and_then(|f| read_fw_info(&dev, dev_idx, f.index).ok());

        let (wired_mask, wireless_mask) = if let Some(rr) = features.get(&feat::EXT_REPORT_RATE) {
            let wm = request_long(&dev, dev_idx, rr.index, 0x00, &[], REQ_TIMEOUT)
                .map(|r| u16::from_be_bytes([r[0], r[1]]))
                .unwrap_or(0x000F);
            let wlm = request_long(&dev, dev_idx, rr.index, 0x01, &[], REQ_TIMEOUT)
                .map(|r| u16::from_be_bytes([r[0], r[1]]))
                .unwrap_or(0x007F);
            (wm, wlm)
        } else {
            (0x000F, 0x007F)
        };

        let bat = features
            .get(&feat::UNIFIED_BATTERY)
            .and_then(|f| read_unified_battery(&dev, dev_idx, f.index).ok());

        drop(dev);

        {
            let mut s = self.session.lock().unwrap_or_else(|p| p.into_inner());
            s.probed = true;
            s.dev_idx = dev_idx;
            s.features = features;
            s.wired_rate_mask = wired_mask;
            s.wireless_rate_mask = wireless_mask;
        }
        *self.caps.lock().unwrap_or_else(|p| p.into_inner()) =
            build_caps(wired_mask, wireless_mask);

        let updated_info = {
            let mut i = self.info.lock().unwrap_or_else(|p| p.into_inner());
            i.asleep = false;
            if let Some(ref fw) = fw_info {
                i.firmware = fw.firmware.clone();
                let (name, model) = friendly_model_name(&raw_name, &fw.model_id);
                i.name = name.clone();
                i.model = model.clone();
                self.detected
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(i.id.0.clone(), (model, name));
            }
            if let Some(b) = bat {
                i.battery = Some(b);
            }
            i.clone()
        };
        self.emit_info(updated_info);
        Ok(())
    }

    fn feat_idx(&self, fid: u16) -> HubResult<(u8, u8)> {
        self.probe_if_needed()?;
        let s = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let f = s
            .features
            .get(&fid)
            .ok_or(HubError::Unsupported("HID++ feature"))?;
        Ok((s.dev_idx, f.index))
    }

    fn req(&self, dev_idx: u8, feat_idx: u8, func: u8, params: &[u8], timeout: Duration) -> HubResult<[u8; 16]> {
        let dev = self.dev.lock().unwrap_or_else(|p| p.into_inner());
        match request_long(&dev, dev_idx, feat_idx, func, params, timeout) {
            Ok(r) => {
                drop(dev);
                self.set_asleep(false);
                Ok(r)
            }
            Err(e) => {
                drop(dev);
                if e == HidppErr::Asleep {
                    self.set_asleep(true);
                }
                Err(e.into_hub("request"))
            }
        }
    }

    /// `0x8100 fn 5`: 255B セクタ全体を読み出す (`off = 239` で末尾16Bを取得)。
    fn read_sector(&self, dev_idx: u8, op_idx: u8, sector: u16) -> HubResult<[u8; SECTOR_SIZE]> {
        let mut buf = [0u8; SECTOR_SIZE];
        let mut off = 0usize;
        while off < SECTOR_SIZE {
            let read_off = if off + 16 <= SECTOR_SIZE {
                off
            } else {
                SECTOR_SIZE - 16
            };
            let [sh, sl] = sector.to_be_bytes();
            let [oh, ol] = (read_off as u16).to_be_bytes();
            let chunk = self.req(dev_idx, op_idx, 0x05, &[sh, sl, oh, ol], REQ_TIMEOUT)?;
            let skip = off - read_off;
            let take = (16 - skip).min(SECTOR_SIZE - off);
            buf[off..off + take].copy_from_slice(&chunk[skip..skip + take]);
            off += take;
        }
        Ok(buf)
    }

    /// `0x8100 fn 6/7/8`: 255B セクタの CRC16-CCITT を更新してフラッシュへ書き込み、読み戻し検証する。
    fn write_sector_verified(
        &self,
        dev_idx: u8,
        op_idx: u8,
        sector: u16,
        data: &[u8; SECTOR_SIZE],
    ) -> HubResult<()> {
        let mut payload = *data;
        let crc = crc16_ccitt(&payload[..SECTOR_SIZE - 2]);
        payload[253..255].copy_from_slice(&crc.to_be_bytes());

        let [sh, sl] = sector.to_be_bytes();
        let [ch, cl] = (SECTOR_SIZE as u16).to_be_bytes();
        // fn 6: memoryAddrWrite(sec_hi, sec_lo, off_hi=0, off_lo=0, count_hi, count_lo)
        self.req(dev_idx, op_idx, 0x06, &[sh, sl, 0x00, 0x00, ch, cl], FLASH_TIMEOUT)?;
        // fn 7: memoryWrite (16B × 16 = 256B, 最終チャンクは 0x00 パディング)
        for chunk in payload.chunks(16) {
            let mut blk = [0u8; 16];
            blk[..chunk.len()].copy_from_slice(chunk);
            self.req(dev_idx, op_idx, 0x07, &blk, FLASH_TIMEOUT)?;
        }
        // fn 8: memoryWriteEnd (フラッシュコミット)
        self.req(dev_idx, op_idx, 0x08, &[], FLASH_TIMEOUT)?;

        // 読み戻し一致検証
        let verify = self.read_sector(dev_idx, op_idx, sector)?;
        if verify != payload {
            return Err(HubError::Protocol(format!(
                "オンボードセクタ 0x{sector:04X} の書き戻し検証が一致しませんでした"
            )));
        }
        Ok(())
    }

    /// 現在のオンボードモード (1=Onboard, 2=Host) とアクティブプロファイルスロット (0..5) を返す。
    fn current_mode_and_slot(&self, dev_idx: u8, op_idx: u8) -> HubResult<(u8, usize)> {
        let mode = self.req(dev_idx, op_idx, 0x02, &[], REQ_TIMEOUT)?[0];
        let cur_r = self.req(dev_idx, op_idx, 0x04, &[], REQ_TIMEOUT)?;
        let cur_sec = u16::from_be_bytes([cur_r[0], cur_r[1]]);
        let slot = if (1..=PROFILE_COUNT as u16).contains(&cur_sec) {
            (cur_sec - 1) as usize
        } else {
            0
        };
        Ok((mode, slot))
    }

    /// 指定スロットが Directory (`0x0000`) で有効化されていることを保証し、
    /// Onboard Mode (`0x01`) でアクティブプロファイルをリロードする。
    fn activate_onboard_slot(&self, dev_idx: u8, op_idx: u8, slot: usize) -> HubResult<()> {
        let dir_raw = self.read_sector(dev_idx, op_idx, SECTOR_DIRECTORY)?;
        let mut dir = DirectorySector::from_bytes(&dir_raw)
            .ok_or_else(|| HubError::Protocol("ディレクトリセクタの読み取りに失敗しました".into()))?;
        let sec = dir.sector_for(slot);
        if dir.ensure_enabled(slot) {
            self.write_sector_verified(dev_idx, op_idx, SECTOR_DIRECTORY, &dir.raw)?;
        }
        // Onboard Mode = 0x01
        self.req(dev_idx, op_idx, 0x01, &[0x01], REQ_TIMEOUT)?;
        // アクティブプロファイルを再ロード
        let [sh, sl] = sec.to_be_bytes();
        self.req(dev_idx, op_idx, 0x03, &[sh, sl], REQ_TIMEOUT)?;
        Ok(())
    }

    /// 現在のアクティブプロファイルセクタを読み→編集→検証付き書き込み→即時反映する共通ヘルパー。
    fn mutate_active_profile<F>(&self, edit: F) -> HubResult<ProfileSector>
    where
        F: FnOnce(&mut ProfileSector) -> HubResult<()>,
    {
        let (dev_idx, op_idx) = self.feat_idx(feat::ONBOARD_PROFILES)?;
        let (_mode, slot) = self.current_mode_and_slot(dev_idx, op_idx)?;
        let sec = (slot + 1) as u16;
        let raw = self.read_sector(dev_idx, op_idx, sec)?;
        let mut prof = ProfileSector::from_bytes(&raw)
            .ok_or_else(|| HubError::Protocol("プロファイルセクタの解析に失敗しました".into()))?;
        edit(&mut prof)?;
        prof.update_crc();
        self.write_sector_verified(dev_idx, op_idx, sec, &prof.raw)?;
        self.activate_onboard_slot(dev_idx, op_idx, slot)?;
        // 既定 DPI インデックスも即座に反映 (fn 12 が非対応なら無視して続行)
        let _ = self.req(
            dev_idx,
            op_idx,
            0x0C,
            &[prof.default_dpi_index() as u8],
            REQ_TIMEOUT,
        );
        Ok(prof)
    }
}

fn read_unified_battery(
    dev: &hidapi::HidDevice,
    dev_idx: u8,
    bat_idx: u8,
) -> Result<Battery, HidppErr> {
    let r = request_long(dev, dev_idx, bat_idx, 0x01, &[], REQ_TIMEOUT)?;
    let percent = r[0].min(100);
    // 0x1004 charging_status: 0=discharging, 1=recharging, 2=almost full, 3=full, 4=slow recharge
    let charging = matches!(r[2], 1..=4);
    Ok(Battery {
        percent: Some(percent),
        charging,
    })
}

impl DeviceDriver for LogitechDriver {
    fn info(&self) -> DeviceInfo {
        self.info.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn caps(&self) -> Capabilities {
        self.caps.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn battery(&self) -> HubResult<Battery> {
        let (dev_idx, bat_idx) = self.feat_idx(feat::UNIFIED_BATTERY)?;
        let dev = self.dev.lock().unwrap_or_else(|p| p.into_inner());
        match read_unified_battery(&dev, dev_idx, bat_idx) {
            Ok(b) => {
                drop(dev);
                self.set_asleep(false);
                let mut i = self.info.lock().unwrap_or_else(|p| p.into_inner());
                i.battery = Some(b);
                Ok(b)
            }
            Err(e) => {
                drop(dev);
                if e == HidppErr::Asleep {
                    self.set_asleep(true);
                }
                Err(e.into_hub("battery"))
            }
        }
    }

    fn read(&self) -> HubResult<DeviceState> {
        let (dev_idx, op_idx) = self.feat_idx(feat::ONBOARD_PROFILES)?;
        let (mode, slot) = self.current_mode_and_slot(dev_idx, op_idx)?;
        let sec = (slot + 1) as u16;
        let raw = self.read_sector(dev_idx, op_idx, sec)?;
        let prof = ProfileSector::from_bytes(&raw)
            .ok_or_else(|| HubError::Protocol("プロファイルセクタの解析に失敗しました".into()))?;

        // バッテリーも最新化 (失敗しても設定読み出し全体は落とさない)
        let _ = self.battery();

        // アクティブ DPI ステージ: オンボードモード時は fn 11 (getCurrentDpiIndex) を優先、
        // 読めなければセクタ既定値を使う。
        let active_stage = if mode == 0x01 {
            self.req(dev_idx, op_idx, 0x0B, &[], REQ_TIMEOUT)
                .ok()
                .map(|r| (r[0] as usize).min(4))
                .unwrap_or_else(|| prof.default_dpi_index())
        } else {
            prof.default_dpi_index()
        };

        let mut settings = BTreeMap::new();
        settings.insert(
            "polling_wireless".into(),
            SettingValue::Choice(prof.wireless_rate_hz()),
        );
        settings.insert(
            "polling_wired".into(),
            SettingValue::Choice(prof.wired_rate_hz()),
        );
        settings.insert("lod".into(), SettingValue::Choice(prof.lod()));
        settings.insert("sleep_min".into(), SettingValue::Num(prof.deep_sleep_min()));
        settings.insert("onboard_mode".into(), SettingValue::Bool(mode == 0x01));

        let profile = ProfileState {
            active: slot as u8,
            names: (1..=PROFILE_COUNT)
                .map(|n| format!("プロファイル {n}"))
                .collect(),
        };

        let mouse = MouseState {
            stages: prof.dpi_stages(),
            active_stage,
            buttons: prof.buttons(),
            macros: vec![],
            adaptive: None,
        };

        Ok(DeviceState {
            profile,
            settings,
            mouse: Some(mouse),
            keyboard: None,
            lighting: BTreeMap::new(),
            peq: None,
        })
    }

    fn apply(&self, change: &Change) -> HubResult<()> {
        match change {
            Change::Profile(idx) => {
                let slot = (*idx as usize).min(PROFILE_COUNT - 1);
                let (dev_idx, op_idx) = self.feat_idx(feat::ONBOARD_PROFILES)?;
                self.activate_onboard_slot(dev_idx, op_idx, slot)?;
                Ok(())
            }
            Change::DpiStages { stages, active } => {
                if !stages.iter().any(|s| s.enabled) {
                    return Err(HubError::Invalid(
                        "DPI ステージは最低 1 つ有効にしてください".into(),
                    ));
                }
                self.mutate_active_profile(|p| {
                    p.set_dpi_stages(stages, *active);
                    Ok(())
                })?;
                Ok(())
            }
            Change::ActiveStage(idx) => {
                let target = (*idx).min(4);
                self.mutate_active_profile(|p| {
                    p.set_default_dpi_index(target);
                    Ok(())
                })?;
                Ok(())
            }
            Change::Button { slot, action } => {
                if *slot >= BUTTON_COUNT {
                    return Err(HubError::Invalid(format!("不正なボタン番号: {slot}")));
                }
                self.mutate_active_profile(|p| {
                    if !p.set_button(*slot, action) {
                        return Err(HubError::Invalid("ボタン割り当てに失敗しました".into()));
                    }
                    Ok(())
                })?;
                Ok(())
            }
            Change::Setting { id, value } => match id.as_str() {
                "polling_wireless" => {
                    let hz = value.as_choice();
                    self.mutate_active_profile(|p| {
                        if !p.set_wireless_rate_hz(hz) {
                            return Err(HubError::Invalid(format!(
                                "未対応の無線ポーリングレート: {hz} Hz"
                            )));
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
                "polling_wired" => {
                    let hz = value.as_choice();
                    self.mutate_active_profile(|p| {
                        if !p.set_wired_rate_hz(hz) {
                            return Err(HubError::Invalid(format!(
                                "未対応の有線ポーリングレート: {hz} Hz"
                            )));
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
                "lod" => {
                    let v = value.as_choice();
                    if !(1..=3).contains(&v) {
                        return Err(HubError::Invalid(format!("不正な LOD 値: {v}")));
                    }
                    self.mutate_active_profile(|p| {
                        p.set_lod(v as u8);
                        Ok(())
                    })?;
                    Ok(())
                }
                "sleep_min" => {
                    let m = value.as_num();
                    self.mutate_active_profile(|p| {
                        p.set_deep_sleep_min(m);
                        Ok(())
                    })?;
                    Ok(())
                }
                "onboard_mode" => {
                    let on = value.as_bool();
                    let (dev_idx, op_idx) = self.feat_idx(feat::ONBOARD_PROFILES)?;
                    let mode_byte = if on { 0x01 } else { 0x02 };
                    self.req(dev_idx, op_idx, 0x01, &[mode_byte], REQ_TIMEOUT)?;
                    if on {
                        let (_, slot) = self.current_mode_and_slot(dev_idx, op_idx)?;
                        self.activate_onboard_slot(dev_idx, op_idx, slot)?;
                    }
                    Ok(())
                }
                _ => Err(HubError::Unsupported("未知の設定項目")),
            },
            _ => Err(HubError::Unsupported("この操作には対応していません")),
        }
    }

    fn run_action(&self, id: &str, _file: Option<&Path>) -> HubResult<ActionOutcome> {
        match id {
            "reset_profile" => {
                let (dev_idx, op_idx) = self.feat_idx(feat::ONBOARD_PROFILES)?;
                let (_mode, slot) = self.current_mode_and_slot(dev_idx, op_idx)?;
                let oob = self.read_sector(dev_idx, op_idx, SECTOR_OOB_PROFILE)?;
                let sec = (slot + 1) as u16;
                self.write_sector_verified(dev_idx, op_idx, sec, &oob)?;
                self.activate_onboard_slot(dev_idx, op_idx, slot)?;
                Ok(ActionOutcome {
                    message: Some(format!("プロファイル {} を工場出荷状態に戻しました", slot + 1)),
                    reload: true,
                })
            }
            _ => Err(HubError::Unsupported("action")),
        }
    }
}
