//! Logitech HID++ 2.0 (PRO X SUPERLIGHT 2) 実機エンドツーエンド検証ツール。
//!
//! 実行方法:
//!   cargo run -p devhub-hid --example logie2e           # 読み取り専用チェック
//!   cargo run -p devhub-hid --example logie2e -- write  # 読み書き往復＋元の値へ復元

use devhub_core::model::*;
use std::env;

fn main() {
    let do_write = env::args().any(|a| a == "write");
    let hub = devhub_hid::connect().expect("HID 初期化失敗");
    let list = hub.scan().expect("scan 失敗");
    let logi = list
        .into_iter()
        .find(|d| d.driver == DriverKind::Logitech)
        .expect("Logitech デバイスが見つかりません");

    println!(
        "Found: {} (VID={:04X} PID={:04X}, transport={:?}, id={})",
        logi.name, logi.vid, logi.pid, logi.transport, logi.id
    );

    let drv = hub.driver(&logi.id).expect("driver open 失敗");
    let info = drv.info();
    println!(
        "Info: name='{}' model='{}' fw={:?} dongle_fw={:?} bat={:?} asleep={}",
        info.name, info.model, info.firmware, info.dongle_firmware, info.battery, info.asleep
    );
    if info.asleep {
        eprintln!("マウスがスリープ中です。マウスを軽く動かしてから再実行してください。");
        std::process::exit(2);
    }

    let state = drv.read().expect("read 失敗");
    println!("State: {state:#?}");

    if !do_write {
        println!("\n(読み取り専用完了。書き込み往復テストは `-- write` を付けて実行してください)");
        return;
    }

    println!("\n=== 書き込み往復テスト開始 ===");
    let orig_mouse = state.mouse.clone().expect("mouse state missing");
    let orig_rate = state
        .settings
        .get("polling_wireless")
        .cloned()
        .unwrap_or(SettingValue::Choice(1000));
    let orig_lod = state
        .settings
        .get("lod")
        .cloned()
        .unwrap_or(SettingValue::Choice(2));
    let orig_sleep = state
        .settings
        .get("sleep_min")
        .cloned()
        .unwrap_or(SettingValue::Num(5.0));

    // 1. Wireless Polling Rate: 2000 Hz 書き込み→読み戻し
    let test_rate = if orig_rate == SettingValue::Choice(2000) {
        1000
    } else {
        2000
    };
    drv.apply(&Change::Setting {
        id: "polling_wireless".into(),
        value: SettingValue::Choice(test_rate),
    })
    .expect("polling_wireless apply 失敗");
    let s1 = drv.read().expect("read after polling 失敗");
    assert_eq!(
        s1.settings.get("polling_wireless"),
        Some(&SettingValue::Choice(test_rate)),
        "polling_wireless 読み戻し不一致"
    );
    assert_eq!(
        s1.settings.get("onboard_mode"),
        Some(&SettingValue::Bool(true)),
        "onboard_mode が ON になっていない"
    );
    println!("[OK] polling_wireless -> {test_rate} Hz & onboard_mode=true");

    // 2. LOD 変更→読み戻し
    let test_lod = if orig_lod == SettingValue::Choice(1) {
        2
    } else {
        1
    };
    drv.apply(&Change::Setting {
        id: "lod".into(),
        value: SettingValue::Choice(test_lod),
    })
    .expect("lod apply 失敗");
    let s2 = drv.read().expect("read after lod 失敗");
    assert_eq!(
        s2.settings.get("lod"),
        Some(&SettingValue::Choice(test_lod)),
        "lod 読み戻し不一致"
    );
    println!("[OK] lod -> {test_lod}");

    // 3. DPI Stages (X/Y 独立) 変更→読み戻し
    let mut test_stages = orig_mouse.stages.clone();
    test_stages[1].x = 1250;
    test_stages[1].y = Some(1000);
    test_stages[1].enabled = true;
    drv.apply(&Change::DpiStages {
        stages: test_stages.clone(),
        active: orig_mouse.active_stage,
    })
    .expect("DpiStages apply 失敗");
    let s3 = drv.read().expect("read after dpi 失敗");
    let m3 = s3.mouse.expect("mouse missing");
    assert_eq!(m3.stages[1].x, 1250);
    assert_eq!(m3.stages[1].y, Some(1000));
    println!("[OK] DPI stage 1 -> 1250x1000 (XY split)");

    // 4. Button remap (G5 -> DPI Cycle) → 読み戻し
    drv.apply(&Change::Button {
        slot: 4,
        action: ButtonAction::Dpi(DpiFn::Cycle),
    })
    .expect("Button apply 失敗");
    let s4 = drv.read().expect("read after button 失敗");
    assert_eq!(
        s4.mouse.as_ref().unwrap().buttons[4],
        ButtonAction::Dpi(DpiFn::Cycle)
    );
    println!("[OK] Button G5 -> Dpi(Cycle)");

    // 5. Sleep time → 読み戻し
    drv.apply(&Change::Setting {
        id: "sleep_min".into(),
        value: SettingValue::Num(10.0),
    })
    .expect("sleep_min apply 失敗");
    let s5 = drv.read().expect("read after sleep 失敗");
    assert_eq!(s5.settings.get("sleep_min"), Some(&SettingValue::Num(10.0)));
    println!("[OK] sleep_min -> 10 min");

    // 6. 元の設定へ復元 (Onboard Mode のまま綺麗に保つ)
    println!("元の設定へ復元中...");
    drv.apply(&Change::Setting {
        id: "polling_wireless".into(),
        value: orig_rate,
    })
    .expect("restore polling 失敗");
    drv.apply(&Change::Setting {
        id: "lod".into(),
        value: orig_lod,
    })
    .expect("restore lod 失敗");
    drv.apply(&Change::Setting {
        id: "sleep_min".into(),
        value: orig_sleep,
    })
    .expect("restore sleep 失敗");
    drv.apply(&Change::DpiStages {
        stages: orig_mouse.stages,
        active: orig_mouse.active_stage,
    })
    .expect("restore dpi 失敗");
    drv.apply(&Change::Button {
        slot: 4,
        action: orig_mouse.buttons[4].clone(),
    })
    .expect("restore button 失敗");

    let final_s = drv.read().expect("final read 失敗");
    println!("=== 全実機往復テスト合格！ ===");
    println!("復元後 State: {final_s:#?}");
}
