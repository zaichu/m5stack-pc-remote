# firmware

M5Stack Core2 for AWS firmware(Rust実装)。旧C++/Arduino/M5Unified版は
Rust版の実運用検証を経て削除済み(#24)。主要機能(Wi-Fi / WOL / STATUS / UI /
REBOOT / SHUTDOWN / Telegram)は実機で動作確認済み。

## 技術構成

`esp-idf-sys`/`esp-idf-svc`/`esp-idf-hal`(std、`binstart`)ベースの **純Rust** 実装。
既存のM5Unified(C++)には依存しない。

| 役割 | クレート |
|---|---|
| 電源管理(AXP192) | `axp192` |
| ディスプレイ(ILI9342C) | `mipidsi` |
| 描画 | `embedded-graphics` |
| タッチ(FT6336U) | `ft6x36` |
| I2Cバス共有 | `embedded-hal-bus` |
| Wi-Fi / NVS / SNTP / HTTP(S) | `esp-idf-svc` |
| HMAC-SHA256 署名 | `hmac` / `sha2` / `hex` |
| Telegram JSON | `serde_json` |
| GPIO / SPI / I2C | `esp-idf-hal` |

### なぜM5Unified(C++)を使わないか

当初は `m5unified` crate(M5Unified C++ライブラリのRustラッパー)を検討し、画面表示の
実機動作までは確認できた。しかしM5UnifiedはESP-IDFの**旧I2Cドライバ**を使うため、
Wi-Fi等でESP-IDFのモダンなドライバ(driver_ng)が同一バイナリにリンクされると、
起動時に必ず `CONFLICT! driver_ng is not allowed to be used with this old driver` で
abortするため採用しない(詳細は #16)。

純Rustスタックにすることで、リンクされるI2Cドライバが1系統に揃い、この競合が
構造的に発生しなくなる。

### バックライトのスリープ判定

`shared/backlight` は点灯状態・タッチの立ち上がり・単調時計の無操作時間から、
無処理・無操作時間のリセット・消灯・復帰を判定する。点灯中は60秒で消灯し、
同じ周期にタッチがあれば無操作時間のリセットを優先する。Telegram操作はこの
タイマーをリセットしない。

I2C操作、成功後の状態更新、復帰時の再描画とタッチの消費は `src/main.rs` が行う。
消灯・復帰のI2C操作が失敗した場合は点灯状態を更新しない。タッチ20ms・STATUS
10秒の周期で処理し、判定の全分岐と60秒の境界はホストテストで確認する。
`make fmt-check`・`make clippy`・`make test` にこのcrateの確認を含む。

### カレンダーの日付更新判定

`shared/calendar-update` は表示済みの日付と現在の日付を比較し、再描画が必要かを
判定する。NTP未同期は `None` とし、未同期が続く間と同期済みの同日中は描き直さない。
未同期から同期、同期から未同期、年月日のいずれかの変化では描き直す。

時刻取得、NTP同期の判定、ローカル日付への変換、描画と表示済み日付の記録は
firmware側に残す。消灯中・Calendar以外の画面では日付更新判定を行わず、ループの
処理順序と20msの待機は維持する。判定の全分岐はホストテストで確認し、
`make fmt`・`make fmt-check`・`make clippy`・`make test` にこのcrateを含む。

### トーストの期限切れ判定

`shared/toast-expiry` はトースト表示の有無と表示開始からの経過時間から、
期限切れかを判定する。表示中は3秒で期限切れになり、表示が無い間は経過時間に
関わらず期限切れにならない。

期限切れ後の表示クリアと再描画は firmware側に残す。ループの処理順序と20msの
待機は維持する。判定の全分岐と3秒の境界はホストテストで確認し、
`make fmt`・`make fmt-check`・`make clippy`・`make test` にこのcrateを含む。

### PC状態の安定通知判定

`shared/notify-stable` はSTATUS確認ごとのPCのオンライン状態から、Telegram通知を
送るかを判定する。初めての観測は通知せず基準値として取り込み、同じ結果が2回
連続したときだけ通知する。起動成功通知で既済のときは何もせず、スリープ指示後の
オフは通知せずオフとして既済に進める。

STATUS取得・画面描画・通知送信は firmware側に残す。ループの処理順序と10秒の
STATUS周期・20msの待機は維持する。判定の全分岐と2回の境界はホストテストで確認し、
`make fmt`・`make fmt-check`・`make clippy`・`make test` にこのcrateを含む。

### バッテリー読み出し要否の判定

`shared/battery-read` はIRQラッチの有無と前回フル読み出しからの経過時間から、
フル読み出し(`read_battery`)が必要かを判定する。ラッチ有りはすぐ読み、
ラッチ無しは10秒の保険で読む。

ラッチ読み失敗時の安全側(読む側)への倒し方・I2Cの読み出し・ラッチのクリア・
描画・通知は firmware側に残す。ループの処理順序と1秒の確認周期・10秒の保険は
維持する。判定の全分岐と10秒の境界はホストテストで確認し、
`make fmt`・`make fmt-check`・`make clippy`・`make test` にこのcrateを含む。

## ハードウェア定義(M5GFXのCore2 autodetect実装に準拠)

- LCD ILI9342C 320x240: MOSI=23, MISO=38(未使用), SCLK=18, DC=15, CS=5、SPI 40MHz
  half-duplex/write-only
- LCDリセット: AXP192 GPIO4 / LCD電源: AXP192 LDO2 3300mV(固定。LCD+タッチ両方の電源のため変更しない) /
  バックライト: AXP192 DCDC3(明るさ設定0〜100%を電圧へ変換。100%で2800mV)
- タッチ FT6336U: I2C 0x38、INT=39
- AXP192: I2C 0x34(タッチと同一バス SDA=21, SCL=22 @400kHz)

## 前提ツール

```bash
cargo install espup ldproxy espflash
espup install --toolchain-version 1.100.0.0 --targets esp32
cd ..
make firmware-rust-src-fix
cd firmware
. ~/export-esp.sh   # 新しいターミナルを開くたびに必要
```

firmware の `rust-toolchain.toml` は channel `esp` を参照する。espup 1.100.0.0 の
rust-srcでは `library/windows-sys` と `library/windows_link` が欠けているため、通常版
Rust 1.100.0 のrust-srcからこれらを補います。`make firmware-rust-src-fix` は両toolchainを
確認して不足分だけコピーするため、繰り返し実行できます。

## セットアップ

```bash
cd firmware
cp config.example.toml config.toml   # Git管理外。実際の値に書き換える
. ~/export-esp.sh
# partitions.csv の絶対パスを sdkconfig.partition-table.defaults に生成する
# (build-dependency の実行順序に依存しないよう、Cargo 起動前に生成する)。
printf 'CONFIG_PARTITION_TABLE_CUSTOM=y\nCONFIG_PARTITION_TABLE_CUSTOM_FILENAME="%s/partitions.csv"\n' "$PWD" > sdkconfig.partition-table.defaults
cargo build --release --target xtensa-esp32-espidf
```

秘密情報は `config.toml`(Git管理外、TOML)にだけ書く。Rustソース(`src/`配下)へ
secretを直接書かない。`build.rs` がビルド時に `config.toml` を読み、
`$OUT_DIR/generated_config.rs` を生成して `src/main.rs` が `include!()` で取り込む。
生成した定数は未使用でも `#[allow(dead_code)]` により警告が出ないため、コンパイラの
unused警告がソース行としてbot token等をビルドログへ出す事故が起きない。旧方式の
`src/config.rs` が残っていると `scripts/check-local-firmware-secrets.sh`
(`make firmware-build` から自動実行)がbuildを止める。

M5Stackの起動時はESP-IDF NVSの `m5remote` namespaceを先に読み、存在するkeyだけ実行時設定へ
反映する。NVSが未設定ならビルド時configをそのまま使うため、既存のbuild/flash運用は
維持される。

対応するNVS key:

| NVS key | config.toml key | 必須/任意 | 用途 |
|---|---|---|---|
| `wifi_ssid` | `wifi_ssid` | 必須 | Wi-Fi SSID |
| `wifi_pass` | `wifi_password` | 必須 | Wi-Fi password |
| `pc_mac` | `pc_mac_address` | 必須 | Wake-on-LAN送信先MACアドレス |
| `wol_port` | `wol_port` | 必須 | Wake-on-LAN送信先port |
| `status_port` | `pc_status_port` | 任意（既定 80） | STATUS確認先port（hostは `pc_ip_address` から導く） |
| `bridge_port` | `bridge_port` | 必須 | m5stack-pc-bridge port |
| `bridge_secret` | `bridge_shared_secret` | 必須 | m5stack-pc-bridge HMAC secret |
| `pc_ip` | `pc_ip_address` | 必須 | m5stack-pc-bridge接続先IP |
| `tg_token` | `telegram_bot_token` | 必須 | Telegram bot token |
| `tg_user_id` | `telegram_allowed_user_id` | 必須 | 許可するTelegram user id |
| `tg_poll_secs` | `telegram_long_poll_timeout_seconds` | 必須 | Telegram long polling timeout |
| `tg_ttl_secs` | `telegram_confirm_ttl_secs` | 必須 | PCの再起動/シャットダウン確認TTL |
| `report_hour` | `daily_report_hour` | 任意（既定 -1、無効） | 定期レポートを送るローカル時刻(0-23、範囲外で無効) |
| `tz_offset` | `timezone_offset_hours` | 任意（既定 0） | UTCからのローカル時刻のずれ(JSTなら9) |
| `brightness` | `brightness` | 任意（既定 100） | 画面の明るさ(0〜100のパーセント) |
| `alexa_url` | `alexa_worker_url` | 任意（既定 空、無効） | Alexa WorkerのWebSocket接続先URL |

この表は `scripts/config_keys.py` が `firmware/build.rs` と `src/app_config.rs` から
導出する対応と機械的に突合される(`make config-key-check`、`make check`に含まれる)。
源码と表のどちらか片方にkeyを足しただけではCIが通らない。

NVS上では全keyを文字列として保存する。`wol_port`、`status_port`、`bridge_port`、
`telegram_long_poll_timeout_seconds`、`telegram_confirm_ttl_secs`、
`daily_report_hour`、`timezone_offset_hours`、`brightness` は起動時に数値へ変換する。
既存NVSに残る `agent_port` / `agent_secret` は移行互換として読み込む。

各値の有効範囲は `shared/config-validation` crateが正本。ビルド時(build.rs)と
NVSイメージ生成時(provision-firmware-nvs.py)は範囲外をエラーで拒否し、
起動時にNVS由来の範囲外値が見つかった場合だけ既定値へ戻す。

secretを差し替えるときは `config.toml` を更新してからNVSイメージを生成し、実機のNVSへ
書き込む。起動時はNVSの値がビルド時configを上書きするため、再build/flashだけでは
新しい値は反映されない。

NVSイメージ生成:

```bash
cd ..
make firmware-nvs-image
```

生成先は `firmware/.nvs-provisioning/m5remote-nvs.bin`。secretを含むため
Git管理外にしている。

実機NVSを書き換える場合:

```bash
python3 scripts/provision-firmware-nvs.py --write --yes --port /dev/ttyUSB0
```

デフォルトは現行partition table(`partitions.csv`)のNVS offset `0x9000`、size `0x4000`。
partition tableを変更した場合は `--offset` と `--size` を指定する。書き込み後は
M5Stackの再起動時に `NVS設定を読み込みました` と表示される。

## 書き込み・モニタ

```bash
espflash flash --monitor --partition-table partitions.csv target/xtensa-esp32-espidf/release/m5remote-rust
```

`--partition-table` は必須。省略すると espflash が自前のテーブルで書き込み、
ビルドと実機のpartition構成が食い違う(詳細は後述のOTA移行手順を参照)。

WSL2から書き込む場合はusbipd-winでUSBデバイスをアタッチしてから実行する。

### OTA対応パーティションテーブルへの移行(Issue #41/#79 Phase 1)

このPRでpartition tableを `partitions_singleapp.csv`(factory 1M)から、
`partitions.csv`(ota_0/ota_1/otadata、Phase 3以降の無線更新用)へ変更する。
partition table自体の位置・構成が変わるため、**USBでの1回限りの移行作業が
必要**で、OTA経由では行えない(#41の設計方針: partition table自体の更新は
OTAの対象にしない)。

**作業前に必ずflashのバックアップを取る。** 移行に失敗した場合の復旧手段は
このバックアップだけになる。

**`espflash flash` は `--partition-table` を明示しないと自前のテーブルを生成して
書き込む。** ESP-IDFのビルドが生成した `partition-table.bin` は使われないため、
指定を忘れると「ビルドは新構成、実機は旧構成」という食い違いが起きる(実際に
移行作業中に踏んだ)。手順3の `--partition-table` は必須。

```bash
# 1) バックアップ。read-flashは大きいサイズだと "Corrupt data" で失敗することが
#    あるため、256KB単位に分割して結合する。先頭2MBで bootloader / partition
#    table / nvs / app をすべて含む(残りは未使用領域)。
for i in $(seq 0 7); do
  off=$(printf "0x%x" $((i * 0x40000)))
  espflash read-flash --port /dev/ttyUSB0 $off 0x40000 /tmp/chunk-$i.bin
done
cat /tmp/chunk-{0,1,2,3,4,5,6,7}.bin > backup-2mb-$(date +%Y%m%d).bin

# バックアップの中身を検証する(0x8000のpartition tableが読めることを確認)
dd if=backup-2mb-$(date +%Y%m%d).bin of=/tmp/pt.bin bs=4096 skip=8 count=1
python3 firmware/.embuild/espressif/esp-idf/*/components/partition_table/gen_esp32part.py /tmp/pt.bin

# 2) 全消去(古いpartition tableと app、NVSの中身をすべて消す)
espflash erase-flash --port /dev/ttyUSB0

# 3) 新しいpartition tableとfirmwareを書き込む(--partition-table 必須)
cd firmware
# partitions.csv の絶対パスを sdkconfig.partition-table.defaults に生成する
# (build-dependency の実行順序に依存しないよう、Cargo 起動前に生成する)。
printf 'CONFIG_PARTITION_TABLE_CUSTOM=y\nCONFIG_PARTITION_TABLE_CUSTOM_FILENAME="%s/partitions.csv"\n' "$PWD" > sdkconfig.partition-table.defaults
cargo +esp build --release --target xtensa-esp32-espidf
python3 ../scripts/verify-partition-table.py   # ビルド成果物の構成を確認
espflash flash --port /dev/ttyUSB0 \
  --partition-table partitions.csv \
  target/xtensa-esp32-espidf/release/m5remote-rust

# 4) 実機に書かれたテーブルを読み戻して確認する。手順3を誤ると旧構成のままになる
espflash read-flash --port /dev/ttyUSB0 0x8000 0x1000 /tmp/actual-pt.bin
python3 .embuild/espressif/esp-idf/*/components/partition_table/gen_esp32part.py /tmp/actual-pt.bin

# 5) NVSを再投入する(2)の全消去でWi-Fi設定等が消えているため必須
cd ..
python3 scripts/provision-firmware-nvs.py --write --yes --port /dev/ttyUSB0

# 6) 起動確認。シリアルログで partition table に ota_0 / ota_1 / otadata が並び、
#    `Loaded app from partition at offset 0x10000` と
#    AXP192 initialized / display initialized / Wi-Fi connected /
#    telegram: polling task started が出ることを確認する
espflash monitor --port /dev/ttyUSB0
```

失敗した場合は、バックアップから復旧する。

```bash
espflash write-bin --port /dev/ttyUSB0 0x0 backup-2mb-<日付>.bin
```

erase-flashを伴わずpartition tableだけをin-placeで更新する場合の注意
(2026-10-01、旧factory構成からtwo-OTA構成への実機更新で確認。Issue #211):

- NVSサイズが縮小する変更(0x6000→0x4000など)では、`m5remote` namespace自体は
  残ってもキーエントリが欠落し得る。欠落するとfirmwareは起動時にビルド時configへ
  フォールバックし、config.tomlが実値でない環境ではWi-Fiが
  `ESP_ERR_TIMEOUT` で一切接続しなくなった。
- 作業前にNVS領域全体を退避する(`espflash read-flash --port /dev/ttyUSB0 0x9000
  <旧size> nvs-backup.bin`)。退避ファイルは作業が終わるまで消えない場所へ置く。
- 書き換え後の検証はWi-Fi接続で行う。`NVS設定を読み込みました` のログは
  namespaceを開けた時点で出るため、キー欠落の検出にはならない。
- 欠落していたら、旧NVSの有効データが先頭<新size>に収まることを確認した上で、
  退避イメージの先頭<新size>を書き戻す(2026-10-01の復旧では先頭0x3000に有効
  データが収まることを確認してから書き戻した)。収まらない末尾のキーは戻らない。
  旧イメージを<旧size>のまま書き戻すと直後のotadata(0xd000)を壊すため不可。
- 書き戻しで足りない場合は `python3 scripts/provision-firmware-nvs.py --write
  --yes --port /dev/ttyUSB0` でconfig.tomlの実値から再投入する。

移行後は、実機での確認結果(日時・確認範囲)をIssue #79に記録してからmergeする
(実機を伴わない自動テストだけでは、実際のチップへ書き込んだときの動作を保証
できないため)。

### シリアルを自前スクリプトで読むときの注意

ESP32の自動リセット回路はUSB-UARTのDTR/RTSでENとGPIO0を駆動する。pyserial等で
ポートを開閉すると、closeのタイミングでこの2線の状態次第では**ダウンロードモード
(bootloader)のまま止まり、アプリが起動しない**。この状態は画面が真っ暗になるだけで
シリアルにも何も出ないため、故障と紛らわしい。

自前でポートを開く場合は、closeの前に両線を解放する。

```python
ser.dtr = False
ser.rts = False
ser.close()
```

ダウンロードモードで止まってしまった場合は次で復帰する。

```bash
espflash reset --port /dev/ttyUSB0
```

## 実装済み機能

Phase 1相当(Wi-Fi / WOL / STATUS / タッチUI)に加え、既存C++実装の設計を移植した
以下を実装済み:

- **REBOOT / SHUTDOWN / SLEEP**(`src/bridge_client.rs`): m5stack-pc-bridgeへのHMAC-SHA256署名付きPOST（wire protocol は `shared/pc-remote-signing/src/lib.rs` を正本とする）。本文 `{"confirm":true}` 必須をC++版と揃えてある。NTP未同期のクロックでは送信前に弾く。SLEEPのbridge側200応答は実行成功ではなく受理(実行開始)の意味で、実行の成否は応答に含められない。受理後はオフになるのを待ってから、オンに戻るまで「PCが停止しました。」の通知を抑止する。
  画面上はPCがオンのときだけボタンが出て、確認画面(CANCEL/OK)を必ず経由する。SLEEPはTelegramのみで、本体ボタンは出さない。
- **Telegram連携**(`src/telegram.rs`): Bot APIへのアウトバウンドHTTPS long polling。
  `/status` `/wake` `/reboot` `/shutdown` `/sleep` `/update` `/confirm_reboot <nonce>`
  `/confirm_shutdown <nonce>` `/confirm_sleep <nonce>` `/confirm_update <nonce>` とインラインキーボードによる確認。`from.id` が
  `TELEGRAM_ALLOWED_USER_ID` と一致しない更新は実行しない。確認nonceは単回使用・TTL付きで、
   一致・不一致・期限切れのいずれでも消費する。M5Stackの起動後の最初のバッチはoffsetを進めるだけで
   実行しない。TLSはルートCAをピン留めして検証する(`src/telegram_root_ca.rs`、
  C++版 `telegram_root_ca.h` と同じ証明書)。
  専用スレッドで動かすため、long pollingがタッチUIやSTATUS更新を止めない。
  電源操作はUIスレッドとの間を `Mutex` で直列化する(C++版のFreeRTOSミューテックス相当)。
- **firmware更新通知**: Telegram設定時、通知スレッド起動から3分後に初回確認し、以後6時間ごとにbridgeの署名検証済みmanifestを確認する。起動直後の通信集中を避け、1日4回に抑える。60秒周期の通知ループで判定するため、送信待ちなどで確認は遅れる場合がある。
  現在の版と通知済みの版の両方より数値比較で新しい版だけを通知し、比較不能・取得失敗・署名不一致は通知しない。通知済みの記憶は再起動で消える。
  文面: 「新しいfirmware X が利用可能です(現在 Y)。/update で更新できます」。既存Notifierのキューへ入れた時点で通知済みとし、Telegram送信失敗時の再送はしない。
  manifestのHTTPタイムアウトは2秒。確認中もUIとTelegramポーリングは別スレッドで動作する。
- **実行時設定変更**(`src/settings.rs`): `/set_ip <ipv4>`
  `/set_wol_port <n>` `/set_brightness <0-100>` `/settings`(現在値表示)`/confirm_set <nonce>`(手入力フォールバック)。
  対象は `pc_ip_address` / `wol_port` / `brightness` の3値のみで、REBOOT/SHUTDOWNと
  同じnonce確認フローを経由する。値の検証(`config-validation` crate)は確認発行前に行い、
   NVSへの書き込みに成功したときだけ即時反映する。明るさはNVSへ永続化し、M5Stackの起動時と
   変更確定時にバックライト(DCDC3)へ反映する。`wifi_ssid` / `telegram_bot_token` などの
  自己断線し得る値は対象外で、これらはUSB経由のNVS provisioningのまま(#42設計)。
  `/lock`中はREBOOT/SHUTDOWNと同様に変更系コマンドを拒否する。

## 現在のスコープと実機確認結果

初期検証条件は達成済み。現在は実運用検証中:

- [x] ESP32 / M5Stack Core2へRust firmwareをbuild/flashできる
- [x] Wi-Fi接続できる
- [x] STATUS相当の疎通確認ができる(TCP connectプローブ)
- [x] Core2画面にONLINE/OFFLINEとWi-Fi状態を表示できる
- [x] Wake-on-LAN Magic Packetを送信できる(実機のタッチ操作から送信を確認)
- [x] タッチ操作でWAKEできる(実機タップで `touch: x=194 y=194 in_wake_button=true` →
      `WAKE tapped` → `WOL sent` を確認)
- [x] 秘密情報をGitへ入れない構成を維持できる(`config.toml`はGit管理外。Rustソースへ
      secretを直接書かない)
- [x] `make check` にRust firmwareのbuild確認を追加(`make firmware-build`。
      espツールチェーン/ldproxy/`config.toml` が無い環境では警告してスキップ)

2026-09-01時点の実機確認: AXP192初期化、ディスプレイ初期化、タッチコントローラー
初期化(FT6236U、firmware_id=16/panel_id=17をM5GFXの報告値と一致確認)、Wi-Fi接続、
STATUS疎通(PCのオン検出)まで動作を確認済み。タッチはFT6x36のレポートレジスタを
5秒ごとにダンプし、未タッチ時に `td_status=0` を正しく読めることまで確認した。

タッチ座標系については、`ft6x36` の `Orientation::Portrait`(ドライバのデフォルト)が
恒等変換であり、Core2のタッチパネルは既にディスプレイと同じ座標系(x 0..319、
y 0..279。y 240..279 は画面下の物理ボタン帯)で報告するため、変換不要と確認した。
WAKEボタンの当たり判定は `y >= 180` で、画面上の緑ボタンと画面下の物理ボタン帯の
どちらのタップでも成立する。

Wi-Fiは15秒ごとにリンク状態を確認し、切断されていれば再接続する(C++版
`connectWifi()` の再試行間隔と同じ方針)。
