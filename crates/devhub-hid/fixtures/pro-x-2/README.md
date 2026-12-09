# PRO X SUPERLIGHT 2 (`046D:C54D` / `046D:C09B`) HID++ 2.0 Fixtures

実機 (`PRO X 2`, WPID `0x40A9`, Wired PID `0xC09B`, FW `MPM 32.05.B0029`,
LIGHTSPEED Receiver `046D:C54D` FW `07.02.B0011`) から採取した読み取り専用フレーム記録。

## Feature Discovery (`0x0000` / `0x0001`)
- Protocol: HID++ 4.2 (`11 01 00 1a 04 02 aa ...`)
- Features (32 entries):
  - `[00] 0x0000` IROOT (v2)
  - `[01] 0x0001` IFEATURESET (v2)
  - `[02] 0x0003` FW_INFO (v7) -> `MPM v32.05.B0029`, `model_id = 40a9c09b0000`
  - `[03] 0x0005` DEVICE_NAME (v5) -> `"PRO X 2"` (type=3)
  - `[06] 0x1004` UNIFIED_BATTERY (v5) -> `4b 08 00` (75%, discharging)
  - `[09] 0x2202` EXTENDED_ADJUSTABLE_DPI (v0) -> 100–44000 DPI, XY independent, LOD 1..3
  - `[10] 0x8090` MODE_STATUS (v3) -> `00 03` (config `00 0c`)
  - `[12] 0x8061` EXTENDED_ADJUSTABLE_REPORT_RATE (v0) -> wired `0x000F` (125–1K), wireless `0x007F` (125–8K)
  - `[13] 0x8100` ONBOARD_PROFILES (v0) -> `mem_model=1, prof_fmt=7, prof_cnt=5, btn_cnt=5, sec_cnt=16, sec_size=255`

## Sector `0x0000` (Directory, 255B, BE CRC16-CCITT = `0x4037`)
```
+00: 00 01 01 ff 00 02 00 ff 00 03 00 ff 00 04 00 ff
+10: 00 05 00 ff ff ff ff ff ff ff ff ff ff ff ff ff
... (0xFF padding) ...
+F0: ff ff ff ff ff ff ff ff ff ff ff ff ff 40 37
```

## Sector `0x0001` (Profile Format 7, 255B, BE CRC16-CCITT = `0x84DB`)
```
+00: 03 03 00 00 20 03 20 03 02 b0 04 b0 04 02 40 06
+10: 40 06 02 60 09 60 09 02 80 0c 80 0c 02 00 00 00
+20: 00 ff 00 ff ff ff ff ff ff ff ff ff 3c 00 2c 01
+30: 80 01 00 01 80 01 00 02 80 01 00 04 80 01 00 08
+40: 80 01 00 10 ff ff ff ff ff ff ff ff ff ff ff ff
... (0xFF padding) ...
+D0: 03 00 00 00 00 00 1f 40 00 00 00 03 00 00 00 00
+E0: 00 1f 40 00 00 00 03 00 00 00 00 00 1f 40 32 00
+F0: 00 03 00 00 00 00 00 1f 40 32 00 00 03 84 db
```

## Sleep Detection (Short Report `0x10`, `UP=0xFF00, U=0x0001`)
- Receiver FW: `10 ff 81 f1 01 07 02` / `10 ff 81 f1 02 00 11` (`07.02.B0011`)
- Mouse asleep error to Long/Short request: `10 01 8f 00 1e 08 00` (`0x08` = `RESOURCE_ERROR`)
