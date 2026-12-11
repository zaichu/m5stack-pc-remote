# Alexa連携

アレクサに話しかけて、PC の起動・シャットダウン・再起動をします。

```text
Echo → アレクサのルーティン(自然な言い方) → カスタムスキル(Alexa-hosted)
  → Cloudflare Worker(命令の受け箱) ← M5Stack が外向きに取りに行く
  → 既存の WOL / m5stack-pc-bridge
```

Telegram 経由の操作は今のまま動きます。Alexa 経路は任意機能で、Worker が止まっても
Telegram 経路と本体操作には影響しません。M5Stack 側の取り出し実装は #311 です。

## 対応する声かけ

| 言い方 | 動作 |
| --- | --- |
| アレクサ、パソコンをつけて | 起動 (WOL) |
| アレクサ、パソコンを消して | 確認の後にシャットダウン |
| アレクサ、パソコンを再起動して | 確認の後に再起動 |

確認はスキルが「よろしいですか」と聞き、「はい」で実行します。
返答は「パソコンを起動します」など短く答えます。

## 秘密の置き場所

| 秘密 | 置き場所 | 用途 |
| --- | --- | --- |
| `ALEXA_WORKER_SECRET` | `wrangler secret` とスキルの環境変数 | スキル→Worker の Bearer 認証 |
| `BRIDGE_SHARED_SECRET` | `wrangler secret` と `m5stack-pc-bridge` / firmware の設定 | M5Stack→Worker の HMAC 認証。既存の `shared_secret` / `bridge_shared_secret` と同じ値 |

どちらもランダムな長い値にします。リポジトリ・テスト・docs に実値を書きません。
`ALEXA_WORKER_SECRET` をスキル以外に渡しません。`BRIDGE_SHARED_SECRET` を
Telegram やスキルに渡しません。値を変えたら置き場所のすべてを更新します。

## 手順 A: Worker を作る

前提: Cloudflare アカウント(無料プラン)、Node.js、`wrangler`。

```bash
npm install -g wrangler
wrangler login
```

KV を作り、表示された id を `cloudflare-worker/wrangler.toml` の
`id` へ入れます(この編集はコミットしません)。

```bash
wrangler kv namespace create ALEXA_COMMANDS
```

秘密を登録します(値は画面に出さず、そのまま貼り付けます)。

```bash
wrangler secret put ALEXA_WORKER_SECRET
wrangler secret put BRIDGE_SHARED_SECRET
```

デプロイします。

```bash
wrangler deploy
```

表示された `https://m5stack-alexa-commands.<subdomain>.workers.dev` が
スキルの `WORKER_BASE_URL` と M5Stack の取り出し先(#311)になります。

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

取り出し側の署名確認は、M5Stack と同じ canonical 文字列で計算します。
詳細は [Security](security.md) の HMAC 署名と `shared/pc-remote-signing` を参照し、
`GET` / `/command` / 空ボディで署名します。

## 手順 B: スキルを作る

Alexa 開発者コンソールで作ります。Alexa-hosted は Amazon 持ちの無料枠で、
支払い方法の登録は要りません。

1. [Alexa 開発者コンソール](https://developer.amazon.com/alexa/console/ask)を開き、
   Create Skill を選びます。
2. Skill name は `PCリモコン`、言語は Japanese (JP)、種類は Custom、
   ホスティングは Alexa-hosted (Node.js) を選びます。
3. Build タブの Invocation で呼び出し名を `パソコンリモコン` にします。
4. JSON Editor に `alexa-skill/interactionModels/custom/ja-JP.json` の中身を貼り、
   Save して Build Model します。
5. Code タブの lambda に `alexa-skill/lambda/index.js` と
   `alexa-skill/lambda/package.json` の中身を置き換えます。
6. lambda の Environment Variables に以下を登録します。
   - `WORKER_BASE_URL`: 手順 A の Worker URL
   - `ALEXA_WORKER_SECRET`: 手順 A で `wrangler secret` へ入れたのと同じ値
7. Save して Deploy します。
8. Test タブ(Development ステージ)で以下を試します。
   - `パソコンリモコンでパソコンをつけて` → `パソコンを起動します`
   - `パソコンリモコンでパソコンを消して` → 確認 → `はい` → `パソコンをシャットダウンします`
   - `パソコンリモコンでパソコンを再起動して` → 確認 → `はい` → `パソコンを再起動します`
9. 個人利用のため公開(ベータテスト・公開申請)はしません。Development のまま使います。

`alexa-skill/skill.json` はコンソールで作ったスキルの参照用です。
コンソール作業では使いません。

## 手順 C: ルーティンを作る

アレクサアプリで自然な言い方をスキル呼び出しに割り当てます。
(アプリの文言は版で変わるため、読み替えてください。)

1. アレクサアプリで定型アクションを作ります。
2. 実行条件(音声トリガー)に自然な言い方を入れます。
3. アクションに「カスタム」を選び、スキル呼び出し文を入れます。

| 音声トリガー | カスタム動作の文 |
| --- | --- |
| パソコンをつけて | パソコンリモコンで起動して |
| パソコンを消して | パソコンリモコンでシャットダウンして |
| パソコンを再起動して | パソコンリモコンで再起動して |

シャットダウンと再起動は確認が必要なため、カスタム動作を2つ続けます。
1つ目が上表の文、2つ目が `はい` です。1つ目でスキルが確認を聞き、
2つ目で確定します。作った後は各ルーティンを一度ずつ試します。

## Worker API 仕様(#311 向け)

M5Stack の取り出し実装(#311)はこの仕様に従います。

- `POST /command`: スキルが命令を置きます。
  `Authorization: Bearer <ALEXA_WORKER_SECRET>` が必須です。
  本文は `{"command":"wake" | "shutdown" | "reboot"}` のみです。
  成功は `{"ok":true}` を返します。
- `GET /command`: M5Stack が命令を取り出します。
  ヘッダー `X-Timestamp` / `X-Nonce` / `X-Signature` で認証します。
  canonical 文字列は `GET` / `/command` / timestamp / nonce / 空ボディの SHA-256 で、
  `BRIDGE_SHARED_SECRET` で署名します。検証の中身は
  `shared/pc-remote-signing` の流用です。timestamp の許容 skew は 60 秒で、
  nonce の文字種と長さの規則は m5stack-pc-bridge と同じです。
  認証失敗の応答本文は理由を出さず `unauthorized` だけを返します。
- 保存は KV の `pending-command` 1件です。取り出したら消します。
  60 秒より古い命令は捨てます。壊れた値は捨てて空として扱います。
- 取り出し成功の応答は `{"command":"wake","created_at":<unix秒>}` です。
  命令が無いときは `{"command":null}` です。
  M5Stack は応答の `(command, created_at)` を覚え、同じ値を二重実行しません。
  (KV の読み取りは結果整合のため、削除直後の再読みで古い値が見える場合があります。)
- nonce は `nonce:<nonce>` で使い切り管理します。
  再利用は `unauthorized` です。
- M5Stack の取り出し間隔は Workers 無料プラン(1日10万回)に十分収まる値にします。
  30 秒間隔なら1日3千回弱です。Worker に届かない・応答が壊れているときは
  何もせず次の回に再試行し、Telegram 処理と画面更新は止めません。

## 料金

Workers と KV は無料プランの範囲で使います。上限を超えたリクエストは
失敗するだけで課金されません。根拠は [Cost Policy](cost.md) を参照してください。

## トラブルシュート

| 症状 | 見る場所 |
| --- | --- |
| `POST /command` が 401 | `ALEXA_WORKER_SECRET` が wrangler 側とスキルの環境変数で一致しているか |
| `GET /command` が 401 | M5Stack の時計(NTP)、nonce の使い回し、署名対象の path と空ボディ |
| いつも `{"command":null}` | 置いた命令が 60 秒以内か、スキルが `{"ok":true}` を受けているか |
| ルーティンが反応しない | 呼び出し名と対話モデルの Build 済みか、カスタム動作の文 |
| スキルが「送れませんでした」 | `WORKER_BASE_URL` と Worker の稼働、無料プランの上限到達 |

## やらないこと

- 家電スキル(Smart Home)・アカウント連携は使いません。
- PC の状態をアレクサアプリに出しません。
