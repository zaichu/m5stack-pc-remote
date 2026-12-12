# Alexa連携

アレクサに話しかけて、PC の起動・シャットダウン・再起動をします。

```text
Echo → アレクサのルーティン(自然な言い方) → カスタムスキル(自前のHTTPSエンドポイント)
  → Cloudflare Worker(署名検証と Durable Object 経由の即時配送)
  → M5Stack が WebSocket を外向きに張りっぱなしにして受け取る
  → 既存の WOL / m5stack-pc-bridge
```

Telegram 経由の操作は今のまま動きます。Alexa 経路は任意機能で、Worker が止まっても
Telegram 経路と本体操作には影響しません。M5Stack 側の取り出し実装は #311 です。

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

確認はスキルが「よろしいですか」と聞き、利用者が「はい」と答えたら実行します。
返答は「パソコンを起動します」など短く答えます。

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

D1 を作り、表示された id を `cloudflare-worker/wrangler.toml` の
`database_id` へ入れます(この編集はコミットしません)。

```bash
wrangler d1 create m5stack-alexa-commands
```

秘密を登録します(値は画面に出さず、そのまま貼り付けます)。

```bash
wrangler secret put ALEXA_WORKER_SECRET
wrangler secret put BRIDGE_SHARED_SECRET
```

スキル ID(`ALEXA_SKILL_ID`)は手順 B でスキルを作った後に登録します。

テーブルを作ってデプロイします。

```bash
wrangler d1 migrations apply COMMANDS_DB --remote
wrangler deploy
```

表示された `https://m5stack-alexa-commands.<subdomain>.workers.dev` が
スキルのエンドポイントと M5Stack の取り出し先(#311)になります。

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
6. Test タブ(Development ステージ)で以下を試します。
   - `パソコンリモコンでパソコンをつけて` → `パソコンを起動します`
   - `パソコンリモコンでパソコンを消して` → 確認 → `はい` → `パソコンをシャットダウンします`
   - `パソコンリモコンでパソコンを再起動して` → 確認 → `はい` → `パソコンを再起動します`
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

## Worker API 仕様(#311 向け)

M5Stack の取り出し実装(#311)はこの仕様に従います。

- `POST /command`: 手動の命令登録です。
  `Authorization: Bearer <ALEXA_WORKER_SECRET>` が必須です。
  本文は `{"command":"wake" | "shutdown" | "reboot"}` のみです。
  成功は `{"ok":true}` を返します。
  D1 へ保存した上で Durable Object へ best-effort で送ります。
  つながっている M5Stack にはすぐ届き、つながっていなくても D1 に残るため
  取り出しで拾えます。
- `POST /alexa`: スキルのエンドポイントです。Alexa からの呼び出しだけを受けます。
  `Signature` と `SignatureCertChainUrl` の検証(下記)を必ず通します。
  検証に失敗したら理由を出さず `bad request` (400) を返します。
  命令の確定時だけ Durable Object の `POST /push` 経由で
  つながっている M5Stack へ送ります。D1 への保存はしません。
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
- `GET /command`: M5Stack が命令を取り出す方式です。撤去までの間だけ残します。撤去は #315 で行います。
  新しい M5Stack(#315)は取り出しを使わないため、
  `POST /alexa` は D1 へ残しません。
  ヘッダー `X-Timestamp` / `X-Nonce` / `X-Signature` で認証します。
  canonical 文字列は `GET` / `/command` / timestamp / nonce / 空ボディの SHA-256 で、
  `BRIDGE_SHARED_SECRET` で署名します。検証の中身は
  `shared/pc-remote-signing` の流用です。timestamp の許容 skew は 60 秒で、
  nonce の文字種と長さの規則は m5stack-pc-bridge と同じです。
  認証失敗の応答本文は理由を出さず `unauthorized` だけを返します。
- 保存は D1 の `pending_command` 1行です。取り出しは
  `DELETE ... RETURNING` の1文で確定と削除を原子的に行います。
  60 秒より古い命令は取り出し前に捨てます。壊れた値は捨てて空として扱います。
- 取り出し成功の応答は `{"command":"wake","created_at":<unix秒>}` です。
  命令が無いときは `{"command":null}` です。
  M5Stack は応答の `(command, created_at)` を覚え、同じ値を二重実行しません。
- nonce は `seen_nonces` で使い切り管理します。
  再利用は `unauthorized` です。命令が無い取り出しでも記録し、
  空応答の使い回しを塞ぎます。古い nonce は取り出しのついでに消します。
- M5Stack の取り出し間隔は Workers 無料プラン(1日10万回)に十分収まる値にします。
  30 秒間隔なら1日3千回弱です。firmware の `alexa_worker_url` に Worker の URL を入れ、
  署名の鍵は `bridge_shared_secret` をそのまま使います。`alexa_worker_url` が空なら
  取り出しは無効です。Worker に届かない・応答が壊れているときは
  何もせず次の回に再試行し、Telegram 処理と画面更新は止めません。

Alexa 呼び出しの検証(Worker 内の `verify_alexa_signature` 等が正本):

1. `SignatureCertChainUrl` が `https://s3.amazonaws.com/echo.api/` 配下であること。
   取得元はこの許可リストで保証するため、証明書はリクエストのたびに取り直します。
   D1 への保存はしません。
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
- 公開前に Test タブの全発話とルーティンの再試行、D1 の上限到達時の挙動を確認します。

## 料金

Worker と D1 と Durable Objects は無料プランの範囲で使います。上限を超えたリクエストやクエリは
失敗するだけで課金されません。Durable Objects 無料枠は1日あたり
リクエスト10万回・実行時間 13,000 GB-s、SQLite の行読み500万行・行書き10万行、保存 5GB です。
リクエストには HTTP・WebSocket メッセージ・alarm が含まれますが、
外向きの WebSocket メッセージと WebSocket の protocol ping は数えず、
入ってくる WebSocket メッセージは 20 件で課金計算上の 1 リクエストになり、
`setWebSocketAutoResponse` の応答は壁時計も進めず課金しません。
1日の想定量は次の通りです。M5Stack 1台が `GET /ws` で1本の WebSocket を張り、
切れたらつなぎ直します(1日数回程度)。生存確認は 30 秒間隔の `ping`→`pong` で
1日2880回になりますが、`setWebSocketAutoResponse` が応答するため
Durable Object を起こさず、壁時計もリクエスト数も消費しません。
命令は個人利用で1日数回のため、Durable Object への HTTP(`POST /push`)と
外向きメッセージは1日100回未満、実行時間は処理の瞬間だけで Hibernation 中は進みません。
nonce の記録は接続ごとに数行で、保存 5GB に届きません。
いずれも無料枠に十分収まります。詳しい根拠は [Cost Policy](cost.md) を参照してください。
`POST /alexa` が D1 へ残さないため、
#314 のデプロイから #315 の firmware 更新までは Alexa 経路が使えません(短い移行期間の想定です)。
`POST /command` の手動登録と `GET /command` の取り出しは #315 の撤去まで残ります。

## トラブルシュート

| 症状 | 見る場所 |
| --- | --- |
| `POST /command` が 401 | `ALEXA_WORKER_SECRET` が wrangler 側と手元の環境変数で一致しているか |
| `GET /command` が 401 | M5Stack の時計(NTP)、nonce の使い回し、署名対象の path と空ボディ |
| `GET /ws` が 401 | 時計(NTP)、nonce の使い回し、署名対象が `GET` / `/ws` / 空ボディか。クエリ名は `timestamp` / `nonce` / `signature` |
| アレクサが「PCリモコンにつながっていません」と答える | M5Stack の WebSocket が切れている。直してからもう一度話しかけ、命令は残らないため再送が必要 |
| いつも `{"command":null}` | 置いた命令が 60 秒以内か、D1 マイグレーションの適用済みか |
| スキルが黙る・400が多い | エンドポイント URL の `/alexa`、対話モデルの Build 済みか、スキル ID の登録、証明書 URL の到達性 |
| ルーティンが反応しない | 呼び出し名と対話モデルの Build 済みか、カスタム動作の文 |
| D1 の上限エラー | 無料枠超過。取り出し間隔を伸ばすか、有料化せず失敗として扱う |

## やらないこと

- 家電スキル(Smart Home)・アカウント連携は使いません。
- PC の状態をアレクサアプリに出しません。
