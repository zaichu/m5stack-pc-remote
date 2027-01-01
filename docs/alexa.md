# Alexa連携

アレクサに話しかけて、PC の起動・シャットダウン・再起動をします。

```text
Echo → アレクサのルーティン(自然な言い方) → カスタムスキル(自前のHTTPSエンドポイント)
  → Cloudflare Worker(署名検証と Durable Object 経由の即時配送)
  → M5Stack が WebSocket を外向きに張りっぱなしにして受け取る
  → 既存の WOL / m5stack-pc-bridge
```

Telegram 経由の操作は今のまま動きます。Alexa 経路は任意機能で、Worker が止まっても
Telegram 経路と本体操作には影響しません。M5Stack 側の WebSocket 受け取り実装は #315 です。

スキルの応答処理は Cloudflare Worker 内の Rust で動きます。
Alexa-hosted は 2026-12-08 に新規作成が終了したため使いません。
AWS Lambda の自前ホスティングは支払い方法の登録が必要になるため使いません。
どちらもコストゼロの条件を満たさないためです。

## 対応する声かけ

| 言い方 | 動作 |
| --- | --- |
| アレクサ、パソコンをつけて | 起動 (WOL) |
| アレクサ、パソコンを消して | 確認の後にシャットダウン |
| アレクサ、パソコンを再起動して | 確認の後に再起動 |

シャットダウンと再起動では、スキルが「よろしいですか」と聞き、利用者が「はい」と答えたら指示を送ります。

## 秘密の置き場所

| 秘密 | 置き場所 | 用途 |
| --- | --- | --- |
| `ALEXA_WORKER_SECRET` | `wrangler secret` | 手動の命令登録 (`POST /command`) の Bearer 認証 |
| `BRIDGE_SHARED_SECRET` | `wrangler secret` と `m5stack-pc-bridge` / firmware の設定 | M5Stack→Worker の HMAC 認証。既存の `shared_secret` / `bridge_shared_secret` と同じ値 |
| `ALEXA_SKILL_ID` | `wrangler secret` | Alexa→Worker の呼び出し先確認(`amzn1.ask.skill.` で始まる ID)。開発者コンソールのスキル一覧で確認します |

どちらもランダムな長い値にします。リポジトリ・テスト・docs に実値を書きません。
`BRIDGE_SHARED_SECRET` を Telegram やスキルに渡しません。値を変えたら置き場所のすべてを更新します。

## 手順 A: Worker を作る

前提: Cloudflare アカウント(無料プラン)、Node.js、`wrangler`。

秘密を登録します(値は画面に出さず、そのまま貼り付けます)。

```bash
wrangler secret put ALEXA_WORKER_SECRET
wrangler secret put BRIDGE_SHARED_SECRET
```

スキル ID(`ALEXA_SKILL_ID`)は手順 B でスキルを作った後に登録します。

デプロイします。

```bash
wrangler deploy
```

表示された `https://m5stack-alexa-commands.<subdomain>.workers.dev` が
スキルのエンドポイントと M5Stack の WebSocket 接続先になります。

#313 以前で D1(`m5stack-alexa-commands`)を作っていた場合の削除は
統合担当が行います。

動作確認は環境変数にだけ値を置いて行います。

```bash
export WORKER_BASE_URL="https://m5stack-alexa-commands.<subdomain>.workers.dev"
export ALEXA_WORKER_SECRET="貼り付けた値"
curl -s -X POST "$WORKER_BASE_URL/command" \
  -H "Authorization: Bearer $ALEXA_WORKER_SECRET" \
  -H 'Content-Type: application/json' \
  -d '{"command":"wake"}'
```

`{"ok":true}` が返れば成功です。秘密を間違えると `unauthorized` (401)、
`{"command"}` が `wake` / `shutdown` / `reboot` 以外だと `bad request` (400) です。

`/alexa` への手動送信はできません。Alexa の署名が無いリクエストは捨てます。
開発者コンソールのテスト機能で確認します(手順 B)。

## 手順 B: スキルを作る

Alexa 開発者コンソールで作ります。エンドポイントは手順 A の Worker です。

1. [Alexa 開発者コンソール](https://developer.amazon.com/alexa/console/ask)を開き、
   Create Skill を選びます。
2. Skill name は `PCリモコン`、言語は Japanese (JP)、種類は Custom、
   ホスティングは自前(Provision your own / self-hosted)を選びます。
   Alexa-hosted は 2026-12-08 に新規作成が終了したため選べません。
3. 作成後にスキル ID(`amzn1.ask.skill.` で始まる値)を控え、
   `wrangler secret put ALEXA_SKILL_ID` で Worker へ登録します。
   Worker はリクエスト内の application ID と照合し、違うスキルの呼び出しを捨てます。
4. エンドポイントに手順 A の Worker URL + `/alexa` を入れます。
   例: `https://m5stack-alexa-commands.<subdomain>.workers.dev/alexa`
5. 対話モデル(JSON Editor)に `alexa-skill/interactionModels/custom/ja-JP.json`
   の中身を貼り、Save して Build Model します。
6. M5Stack を Worker に接続し、Test タブ(Development ステージ)で以下を試します。成功時の返答は指示の送信を知らせるもので、PC の動作完了までは確認しません。
   - `パソコンリモコンでパソコンをつけて` → `パソコンの起動指示を送信しました。`
   - `パソコンリモコンでパソコンを消して` → 確認 → `はい` → `パソコンのシャットダウン指示を送信しました。`
   - `パソコンリモコンでパソコンを再起動して` → 確認 → `はい` → `パソコンの再起動指示を送信しました。`
   - 確認待ちでもう一度 `パソコンを消して` → 実行せず確認を聞き直します
7. 個人利用のため公開(ベータテスト・公開申請)はしません。Development のまま使います。
   公開する場合は下の「公開する場合」を参照します。

`alexa-skill/skill.json` はコンソールで作ったスキルの参照用です。
コンソール作業では使いません。

## 手順 C: ルーティンを作る

アレクサアプリで自然な言い方をスキル呼び出しに割り当てます。
(アプリの文言は版で変わるため、読み替えてください。)

1. アレクサアプリで定型アクションを作ります。
2. 実行条件(音声トリガー)に自然な言い方を入れます。
3. アクションに「カスタム」を選び、スキル呼び出し文を1つ入れます。
4. 作った後は各ルーティンを一度ずつ試します。

| 音声トリガー | カスタム動作の文 |
| --- | --- |
| パソコンをつけて | パソコンリモコンで起動して |
| パソコンを消して | パソコンリモコンでシャットダウンして |
| パソコンを再起動して | パソコンリモコンで再起動して |

シャットダウンと再起動は確認が必要なため、ルーティンは操作の開始までです。
スキルの確認には利用者自身が「はい」と答えます。
ルーティンに「はい」を自動送信させて確認を飛ばす設定にはしません。
#310 の条件どおり、保留中の命令を送る経路はスキルの Yes 応答だけです。

## Worker API 仕様

M5Stack の WebSocket 受け取り(#315)はこの仕様に従います。

- `POST /command`: 手動の命令送信です。
  `Authorization: Bearer <ALEXA_WORKER_SECRET>` が必須です。
  本文は `{"command":"wake" | "shutdown" | "reboot"}` のみです。
  成功は `{"ok":true}` を返します。
  Durable Object を経由して接続中の M5Stack に送信を試みます。応答は受領を保証しません。
  つながっていないときは届かず、命令は残しません。
- `POST /alexa`: スキルのエンドポイントです。Alexa からの呼び出しだけを受けます。
  `Signature` と `SignatureCertChainUrl` の検証(下記)を必ず通します。
  検証に失敗したら理由を出さず `bad request` (400) を返します。
  命令の確定時だけ Durable Object の `POST /push` 経由で
  つながっている M5Stack へ送ります。保存はしません。
  送信に成功すると「指示を送信しました」と答えます。本体での受領や PC の動作は確認できません。
  M5Stack がつながっていないときは `PCリモコンにつながっていません` と答え、
  命令は残しません。確認の流れ(シャットダウン・再起動の「はい」)は今のままです。
- `GET /ws`: M5Stack の WebSocket 接続先です。
  `?timestamp=<unix秒>&nonce=<文字列>&signature=<hex>` で認証します。
  canonical 文字列は `GET` / `/ws` / timestamp / nonce / 空ボディの SHA-256 で、
  `BRIDGE_SHARED_SECRET` で署名します。検証の中身は
  `shared/pc-remote-signing` の流用です。timestamp の許容 skew は 60 秒で、
  nonce の文字種と長さの規則は m5stack-pc-bridge と同じです。
  認証済みの新しい接続が来たら古い接続を閉じます(1台だけ)。
  接続後は Hibernation API で待機し、生存確認は
  `setWebSocketAutoResponse` の `ping`→`pong` で応答します(Durable Object を起こしません)。
  nonce の使い回しは Durable Object 側の記録で塞ぎます。
  再接続のたびに新しい nonce を使うこと(使い回しは 401 になります)。
- Durable Object: クラス `PushHub`、binding `PUSH_DO`、名前 `m5stack` の1つだけを使います。
  無料プランで使える SQLite 版(`new_sqlite_classes`、migration `v1`)です。
  Hibernation 中の待ち時間は課金・上限の対象になりません。
- M5Stack の WebSocket は
  `alexa_worker_url` の `https://` を `wss://` に読み替え、`wss://` はそのまま使い、末尾に `/ws` を付けます。
  firmware の `alexa_worker_url` に Worker の URL を入れ、
  署名の鍵は `bridge_shared_secret` をそのまま使います。`alexa_worker_url` が空なら
  WebSocket は無効です。接続に成功した期間があったら待ち時間は 5 秒に戻し、
  切れたら 5 秒から倍々に伸ばしてつなぎ直し、上限は 60 秒です。
  生存確認は 30 秒間隔の protocol ping で、切れたらすぐ検知してつなぎ直しに
  入ります。切れても Telegram 処理と画面更新は止めません。
  WebSocket は HttpsLock を使わず独立して張りっぱなしにします。
  TLS の領域は PSRAM 配置と動的バッファで賄う想定のため
  (`sdkconfig.defaults` の `CONFIG_MBEDTLS_EXTERNAL_MEM_ALLOC` と
  `CONFIG_MBEDTLS_DYNAMIC_BUFFER`)、実機で Telegram との
  同時動作を確かめてから使います。つなぎ直しの間隔は Rust 側の倍々で決めます。
  切断の後片付けは破棄関数で直接行い、正常終了後の破棄でも異常終了しません。
  届いた `{"command","created_at"}` は `(command, created_at)` が前回と同じなら二重実行しません。

起動・シャットダウン・再起動の期限はすべて作成から30秒です。
`created_at` は命令が確定した Alexa リクエストの署名済み `request.timestamp` を
Unix 秒にした値です。シャットダウン・再起動では「はい」の時刻を使います。
手動の `/command` では Worker の受付時刻を使います。
Worker は送信時、本体は受信時と実行直前に、未来の命令と30秒を超えた命令を破棄します。
本体で時刻同期を確認できない間も、期限を判断できないため全操作を破棄します。
遅れて届いた起動指示で、停止したばかりの PC が再び起動するのを防ぐためです。

Alexa 呼び出しの検証(Worker 内の `verify_alexa_signature` 等が正本):

1. `SignatureCertChainUrl` が `https://s3.amazonaws.com/echo.api/` 配下であること。
   取得元はこの許可リストで保証するため、証明書はリクエストのたびに取り直します。
   保存はしません。
2. 先頭の証明書の有効期間内であること。SAN に `echo-api.amazon.com` が含まれること。鍵が RSA であること。
3. `Signature-256` ヘッダーの RSA-SHA256 署名が本文と一致すること。
4. 本文のスキル ID(`context.System.application.applicationId`)が
   `ALEXA_SKILL_ID` と一致すること。
5. 本文の `request.timestamp` が現在時刻の前後 150 秒以内であること。

## 公開する場合

個人利用のため公開(ベータテスト・公開申請)はしません。Development のまま使います。
#310 の受け入れ条件にある「公開手順」は、この Development での作り方と使い方を指します。

公開する場合は開発者コンソールの Distribution タブから進めますが、
認定が求める証明書チェーンの検証(信頼済みルートまでのパス検証)は
本 Worker では実装していません。取得元 URL の許可リストを信頼の起点にし、
Development の個人利用に限定する判断です。
公開する場合はパス検証の追加が必要です。

- 公開申請にはスキルアイコン、説明文、プライバシーポリシー URL、利用規約 URL、
  配布対象国が要ります。テスト手順書も求められます。
- 認定ではエンドポイントのセキュリティ検証(署名・時刻・証明書の確認)が審査されます。
  本 Worker は `Signature-256` の署名・時刻・先頭証明書
  (有効期限・`echo-api.amazon.com` の SAN・RSA 鍵)・スキル ID を検証します。検証の中身は「Worker API 仕様」の通りです。
- 公開前に Test タブの全発話とルーティンの再試行、無料枠の上限到達時の挙動を確認します。

## 料金

Worker と Durable Objects は無料プランの範囲で使います。上限を超えたリクエストやクエリは
失敗するだけで課金されません。Durable Objects 無料枠は1日あたり
リクエスト10万回・実行時間 13,000 GB-s、SQLite の行読み500万行・行書き10万行、保存 5GB です。
リクエストには HTTP・WebSocket メッセージ・alarm が含まれますが、
外向きの WebSocket メッセージと WebSocket の protocol ping は数えず、
入ってくる WebSocket メッセージは 20 件で課金計算上の 1 リクエストになり、
`setWebSocketAutoResponse` の応答は壁時計も進めず課金しません。
1日の想定量は次の通りです。M5Stack 1台が `GET /ws` で1本の WebSocket を張り、
切れたら 5 秒から倍々に伸ばしてつなぎ直します(上限 60 秒、1日数回程度)。生存確認は 30 秒間隔の `ping`→`pong` で
1日2880回になりますが、`setWebSocketAutoResponse` が応答するため
Durable Object を起こさず、壁時計もリクエスト数も消費しません。
命令は個人利用で1日数回のため、Durable Object への HTTP(`POST /push`)と
外向きメッセージは1日100回未満、実行時間は処理の瞬間だけで Hibernation 中は進みません。
nonce の記録は接続ごとに数行で、保存 5GB に届きません。
いずれも無料枠に十分収まります。詳しい根拠は [Cost Policy](cost.md) を参照してください。

## トラブルシュート

| 症状 | 見る場所 |
| --- | --- |
| `POST /command` が 401 | `ALEXA_WORKER_SECRET` が wrangler 側と手元の環境変数で一致しているか |
| `GET /ws` が 401 | 時計(NTP)、nonce の使い回し、署名対象が `GET` / `/ws` / 空ボディか。クエリ名は `timestamp` / `nonce` / `signature` |
| アレクサが「PCリモコンにつながっていません」と答える | M5Stack の WebSocket が切れている。直してからもう一度話しかけ、命令は残らないため再送が必要 |
| スキルが黙る・400が多い | エンドポイント URL の `/alexa`、対話モデルの Build 済みか、スキル ID の登録、証明書 URL の到達性 |
| ルーティンが反応しない | 呼び出し名と対話モデルの Build 済みか、カスタム動作の文 |

## やらないこと

- 家電スキル(Smart Home)・アカウント連携は使いません。
- PC の状態をアレクサアプリに出しません。
