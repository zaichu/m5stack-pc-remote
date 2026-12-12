# Cost Policy

このプロジェクトの外部操作経路は **コストゼロ** を絶対条件にします。

## 禁止

- 月額課金サービスを運用必須経路にすること。
- 従量課金サービスを運用必須経路にすること。
- 無料枠超過で課金される可能性があるサービスを運用必須経路にすること。
- 有料VPS、常時稼働クラウド、課金型キュー、課金型DBを追加すること。

## 許可

- Telegram Bot APIの通常利用。支払い方法登録や有料オプションを使わないこと。
- 無料・オープンソースのクライアントソフトウェア。
- 既に所有している自宅ルーターのVPN機能。ただし今回の環境では前提にしない。

## 要レビュー

- Cloudflare Workers、Durable Objects、Tailscaleなど、2026-09-01時点で無料プランがある外部サービス。

これらは無料プラン条件や利用上限に依存するため、初期の運用必須経路にはしません。実験的に使う場合でも、課金が発生しないこと、無料枠超過時に失敗すること、支払い方法登録が不要または課金停止できることを事前確認します。

- Cloudflare Workers(無料プラン)と D1(無料プラン)と Durable Objects(無料プラン、SQLite 版)を Alexa 経路に使う場合(docs/alexa.md)。

無料プランは支払い方法の登録が要らず、上限を超えたリクエストやクエリは
失敗するだけで課金されません(有料プランへの自動切替はありません)。
Workers 無料枠は1日10万リクエスト、D1 無料枠は読み500万行/日・書き10万行/日です。
Durable Objects 無料枠は1日あたりリクエスト10万回・実行時間 13,000 GB-s、
SQLite の行読み500万行・行書き10万行、保存 5GB です。
無料プランで使えるのは SQLite 版(`new_sqlite_classes`)だけです。
リクエストには HTTP・WebSocket メッセージ・alarm が含まれ、
外向きの WebSocket メッセージと WebSocket の protocol ping は数えず、
入ってくる WebSocket メッセージは 20 件で課金計算上の 1 リクエストになり、
`setWebSocketAutoResponse` の応答は壁時計も進めず課金しません。
M5Stack の取り出し間隔は上限に十分収まる値(30 秒間隔で1日あたり読み書きとも数千行)にし、
上限到達時は Alexa 経路の操作が失敗するだけで、Telegram 経路や本体操作には影響しません。
料金の根拠は https://developers.cloudflare.com/workers/platform/pricing/ と
https://developers.cloudflare.com/d1/platform/pricing/ と
https://developers.cloudflare.com/durable-objects/platform/pricing/ を参照してください。

1日の想定量は次の通りです。M5Stack 1台が `GET /ws` で1本の WebSocket を張り、
切れたらつなぎ直します(1日数回程度)。生存確認は 30 秒間隔の `ping`→`pong` で、
`setWebSocketAutoResponse` が応答するため Durable Object を起こさず、
壁時計もリクエスト数も消費しません。命令は個人利用で1日数回のため、
Durable Object への HTTP(`POST /push`)と外向きメッセージは
1日100回未満、実行時間は処理の瞬間だけで Hibernation 中は進みません。
nonce の記録は接続ごとに数行で、保存 5GB に届きません。
いずれも無料枠(リクエスト10万回/日・13,000 GB-s/日・行読み500万行/日・
行書き10万行/日)に十分収まります。
