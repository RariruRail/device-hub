//! Logitech HID++ 2.0 / 4.2 トランスポート層。
//!
//! - Long Report (`0x11`, 20B): Usage Page `0xFF00`, Usage `0x0002` — HID++ 2.0 機能通信。
//! - Short Report (`0x10`, 7B): Usage Page `0xFF00`, Usage `0x0001` — レシーバー FW (`0xF1`)、
//!   接続通知 (`0x41`)、休眠エラー (`0x8F`, code `0x08` = `RESOURCE_ERROR`) の監視。

use devhub_core::backend::{HubError, HubResult};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const REPORT_SHORT: u8 = 0x10;
pub const REPORT_LONG: u8 = 0x11;
pub const RECEIVER_IDX: u8 = 0xFF;

/// Device HUB 専用のソフトウェア ID (下位 4 bit、1..=15)。
/// G HUB 等と衝突しにくい固定値を使う。
pub const SW_ID: u8 = 0x0A;

/// HID++ 2.0 Feature IDs (実機 PRO X 2 で列挙済み)。
pub mod feat {
    pub const ROOT: u16 = 0x0000;
    pub const FEATURE_SET: u16 = 0x0001;
    pub const FW_INFO: u16 = 0x0003;
    pub const DEVICE_NAME: u16 = 0x0005;
    pub const UNIFIED_BATTERY: u16 = 0x1004;
    pub const WIRELESS_STATUS: u16 = 0x1D4B;
    pub const EXT_DPI: u16 = 0x2202;
    pub const EXT_REPORT_RATE: u16 = 0x8061;
    pub const MODE_STATUS: u16 = 0x8090;
    pub const ONBOARD_PROFILES: u16 = 0x8100;
}

/// HID++ 1.0 / 2.0 エラー種別。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HidppErr {
    /// デバイスが休眠中またはオフライン (`0x08` RESOURCE_ERROR / 応答タイムアウト)。
    Asleep,
    /// HID++ 2.0 プロトコルエラーコード (`0xFF` フレームの byte 5)。
    Code(u8),
}

impl HidppErr {
    pub fn into_hub(self, ctx: &str) -> HubError {
        match self {
            HidppErr::Asleep => HubError::Disconnected,
            HidppErr::Code(c) => HubError::Protocol(format!("logitech HID++ {ctx}: error 0x{c:02X}")),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FeatureEntry {
    pub index: u8,
    pub version: u8,
    pub flags: u8,
}

/// CRC16-CCITT (init=0xFFFF, poly=0x1021, Big-Endian 格納)。
/// PRO X 2 の `0x8100` セクタ (255B = 253B データ + 2B BE CRC) で実機一致確認済み。
pub fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Long Report (20B) の HID++ 2.0 リクエストを送り、16B の応答ペイロードを返す。
pub fn request_long(
    dev: &hidapi::HidDevice,
    dev_idx: u8,
    feat_idx: u8,
    func: u8,
    params: &[u8],
    timeout: Duration,
) -> Result<[u8; 16], HidppErr> {
    let mut pkt = [0u8; 20];
    pkt[0] = REPORT_LONG;
    pkt[1] = dev_idx;
    pkt[2] = feat_idx;
    pkt[3] = ((func & 0x0F) << 4) | (SW_ID & 0x0F);
    let n = params.len().min(16);
    pkt[4..4 + n].copy_from_slice(&params[..n]);

    if dev.write(&pkt).is_err() {
        return Err(HidppErr::Asleep);
    }

    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 32];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(HidppErr::Asleep);
        }
        let ms = left.as_millis().min(120) as i32;
        match dev.read_timeout(&mut buf, ms) {
            Ok(len) if len >= 6 && buf[0] == REPORT_LONG && buf[1] == dev_idx => {
                // HID++ 2.0 エラー応答: [0x11, dev, 0xFF, feat_idx, func|sw, err_code, ...]
                if buf[2] == 0xFF && buf[3] == feat_idx && (buf[4] & 0x0F) == SW_ID {
                    let code = buf[5];
                    return Err(if code == 0x08 || code == 0x09 {
                        HidppErr::Asleep
                    } else {
                        HidppErr::Code(code)
                    });
                }
                // 正常応答: [0x11, dev, feat_idx, func|sw, payload[16]]
                if buf[2] == feat_idx && (buf[3] & 0x0F) == SW_ID {
                    let mut out = [0u8; 16];
                    let avail = len.saturating_sub(4).min(16);
                    out[..avail].copy_from_slice(&buf[4..4 + avail]);
                    return Ok(out);
                }
            }
            Ok(len) if len >= 6 && buf[0] == REPORT_SHORT && buf[1] == dev_idx && buf[2] == 0x8F => {
                if buf[3] == feat_idx && (buf[4] & 0x0F) == SW_ID {
                    let code = buf[5];
                    return Err(if code == 0x08 || code == 0x09 {
                        HidppErr::Asleep
                    } else {
                        HidppErr::Code(code)
                    });
                }
            }
            Ok(_) => continue,
            Err(_) => return Err(HidppErr::Asleep),
        }
    }
}

/// 同じ VID/PID/(serial) の Short Report コレクション (`UP=0xFF00, U=0x0001`) を開く。
pub fn open_short_channel(vid: u16, pid: u16, serial: Option<&str>) -> Option<hidapi::HidDevice> {
    let api = hidapi::HidApi::new().ok()?;
    let info = api.device_list().find(|d| {
        d.vendor_id() == vid
            && d.product_id() == pid
            && d.usage_page() == 0xFF00
            && d.usage() == 0x0001
            && serial.is_none_or(|s| s.is_empty() || d.serial_number() == Some(s))
    })?;
    let dev = info.open_device(&api).ok()?;
    dev.set_blocking_mode(false).ok();
    Some(dev)
}

/// レシーバー自身 (`0xFF`) のファームウェア文字列を HID++ 1.0 レジスタ `0xF1` から読む。
/// 例: `"07.02.B0011"`。
pub fn read_receiver_firmware(vid: u16, pid: u16, serial: Option<&str>) -> Option<String> {
    let dev = open_short_channel(vid, pid, serial)?;
    let r1 = short_reg_read(&dev, 0xF1, 0x01)?;
    let r2 = short_reg_read(&dev, 0xF1, 0x02)?;
    let major = r1[5];
    let minor = r1[6];
    let build = u16::from_be_bytes([r2[5], r2[6]]);
    Some(format!("{major:02X}.{minor:02X}.B{build:04X}"))
}

fn short_reg_read(dev: &hidapi::HidDevice, reg: u8, sub: u8) -> Option<[u8; 7]> {
    let pkt = [REPORT_SHORT, RECEIVER_IDX, 0x81, reg, sub, 0, 0];
    dev.write(&pkt).ok()?;
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut buf = [0u8; 16];
    while Instant::now() < deadline {
        if let Ok(n) = dev.read_timeout(&mut buf, 50) {
            if n >= 7 && buf[0] == REPORT_SHORT && buf[1] == RECEIVER_IDX && buf[2] == 0x81 && buf[3] == reg && buf[4] == sub {
                let mut out = [0u8; 7];
                out.copy_from_slice(&buf[..7]);
                return Some(out);
            }
        }
    }
    None
}

/// IRoot Ping (`0x0000` fn 1)。応答すれば `(ver_major, ver_minor)` を返す。
pub fn ping(dev: &hidapi::HidDevice, dev_idx: u8) -> Result<(u8, u8), HidppErr> {
    let r = request_long(
        dev,
        dev_idx,
        0x00,
        0x01,
        &[0x00, 0x00, 0xAA],
        Duration::from_millis(220),
    )?;
    if r[2] == 0xAA {
        Ok((r[0], r[1]))
    } else {
        Err(HidppErr::Asleep)
    }
}

/// IFeatureSet (`0x0001`) で全 Feature ID → index テーブルを構築する。
pub fn discover_features(
    dev: &hidapi::HidDevice,
    dev_idx: u8,
) -> Result<HashMap<u16, FeatureEntry>, HidppErr> {
    let r = request_long(
        dev,
        dev_idx,
        0x00,
        0x00,
        &feat::FEATURE_SET.to_be_bytes(),
        Duration::from_millis(300),
    )?;
    let fs_idx = r[0];
    if fs_idx == 0 {
        return Err(HidppErr::Code(0x01));
    }
    let cnt_r = request_long(dev, dev_idx, fs_idx, 0x00, &[], Duration::from_millis(300))?;
    let count = cnt_r[0];
    let mut map = HashMap::with_capacity(count as usize + 1);
    for i in 0..=count {
        if let Ok(fr) = request_long(dev, dev_idx, fs_idx, 0x01, &[i], Duration::from_millis(250)) {
            let fid = u16::from_be_bytes([fr[0], fr[1]]);
            map.insert(
                fid,
                FeatureEntry {
                    index: i,
                    flags: fr[2],
                    version: fr[3],
                },
            );
        }
    }
    Ok(map)
}

/// `0x0005` DEVICE_NAME を読み出す。
pub fn read_device_name(
    dev: &hidapi::HidDevice,
    dev_idx: u8,
    feat_idx: u8,
) -> HubResult<String> {
    let len_r = request_long(dev, dev_idx, feat_idx, 0x00, &[], Duration::from_millis(300))
        .map_err(|e| e.into_hub("getDeviceNameLen"))?;
    let total = len_r[0] as usize;
    let mut raw = Vec::with_capacity(total);
    let mut off = 0usize;
    while off < total {
        let chunk = request_long(
            dev,
            dev_idx,
            feat_idx,
            0x01,
            &[off as u8],
            Duration::from_millis(300),
        )
        .map_err(|e| e.into_hub("getDeviceNameChunk"))?;
        let take = (total - off).min(16);
        raw.extend_from_slice(&chunk[..take]);
        off += take;
    }
    Ok(String::from_utf8_lossy(&raw).trim_end_matches('\0').to_string())
}

/// `0x0003` FW_INFO からアクティブファームウェアとモデル ID (WPID/Wired PID) を取得する。
pub struct FwInfo {
    pub firmware: Option<String>,
    pub model_id: [u8; 6],
}

pub fn read_fw_info(dev: &hidapi::HidDevice, dev_idx: u8, feat_idx: u8) -> HubResult<FwInfo> {
    let r = request_long(dev, dev_idx, feat_idx, 0x00, &[], Duration::from_millis(300))
        .map_err(|e| e.into_hub("getFwCount"))?;
    let count = r[0];
    let mut model_id = [0u8; 6];
    model_id.copy_from_slice(&r[7..13]);
    let mut firmware = None;
    for e in 0..count {
        if let Ok(er) = request_long(dev, dev_idx, feat_idx, 0x01, &[e], Duration::from_millis(300)) {
            let etype = er[0] & 0x0F;
            let active = (er[8] & 0x01) != 0;
            if etype == 0 && (active || firmware.is_none()) {
                let major = er[4];
                let minor = er[5];
                let build = u16::from_be_bytes([er[6], er[7]]);
                firmware = Some(format!("{major:02X}.{minor:02X}.B{build:04X}"));
            }
        }
    }
    Ok(FwInfo { firmware, model_id })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_matches_real_pro_x_2_directory_sector() {
        // 実機 PRO X 2 (046D:C54D) Sector 0x0000 ダンプ (253B + CRC 0x4037)
        let mut dir = [0xFFu8; 253];
        let head: [u8; 20] = [
            0x00, 0x01, 0x01, 0xFF, 0x00, 0x02, 0x00, 0xFF, 0x00, 0x03, 0x00, 0xFF, 0x00, 0x04,
            0x00, 0xFF, 0x00, 0x05, 0x00, 0xFF,
        ];
        dir[..20].copy_from_slice(&head);
        assert_eq!(crc16_ccitt(&dir), 0x4037);
    }
}
