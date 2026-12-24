use super::{Client, ConfirmationTarget, FIRMWARE_VERSION, PendingKind};

impl Client {
    /// `/update`: manifestを取得・検証し、現在の版と比較して確認を求める。
    /// 同じ版なら確認ボタンもnonceも出さない。**無確認で更新はしない。**
    pub(super) fn handle_update_command(&mut self, chat_id: i64) {
        let pc_ip_address = self.settings.pc_ip_address();
        let manifest =
            match crate::ota::fetch_verified_manifest(self.config.as_ref(), &pc_ip_address) {
                Ok(manifest) => manifest,
                Err(e) => {
                    println!("ota: manifest fetch failed: {e}");
                    self.api
                        .send_message(chat_id, "更新情報の取得に失敗しました。");
                    return;
                }
            };
        let order = notify_stable::compare_versions(FIRMWARE_VERSION, &manifest.version);
        let body =
            notify_stable::ota_confirm_text(FIRMWARE_VERSION, &manifest.version, manifest.size);
        if !order.shows_confirm_button() {
            self.api.send_message(chat_id, &body);
            return;
        }
        let nonce = self.issue_confirmation(PendingKind::FirmwareUpdate(manifest));

        let text = format!("{body}\n手入力する場合: /confirm_update {nonce}");
        let confirm_data = format!("confirm:update:{nonce}");
        let cancel_data = format!("cancel:update:{nonce}");
        self.api.send_message_with_confirm_buttons(
            chat_id,
            &text,
            "更新",
            &confirm_data,
            &cancel_data,
        );
    }

    /// `/confirm_update <nonce>` の手入力フォールバック。ボタンが押せない場合に使う。
    pub(super) fn handle_update_confirmation(&mut self, chat_id: i64, supplied: &str) {
        let Some(PendingKind::FirmwareUpdate(confirmed)) =
            self.consume_pending(ConfirmationTarget::FirmwareUpdate, supplied)
        else {
            self.api.send_message(
                chat_id,
                "有効な更新確認がありません。期限切れ、使用済み、またはnonce不一致です。\
                 \nもう一度 /update から実行してください。",
            );
            return;
        };
        self.execute_confirmed_ota_update(chat_id, &confirmed);
    }

    /// 正規の署名があっても確認後に配信物が変わり得るため、両経路で照合し、
    /// 一致したmanifestを再取得せずそのまま書き込みに使う。
    pub(super) fn execute_confirmed_ota_update(
        &mut self,
        chat_id: i64,
        confirmed: &pc_remote_signing::OtaManifest,
    ) {
        let pc_ip_address = self.settings.pc_ip_address();
        match crate::ota::fetch_verified_manifest(self.config.as_ref(), &pc_ip_address) {
            Ok(manifest) if confirmed.same_image(&manifest) => {
                self.execute_ota_update(chat_id, &manifest);
                // OTA中はこのスレッドで受信できないため、失敗後に滞留分を区別する。
                self.cursor.after_ota();
            }
            Ok(_) => {
                println!("ota: firmware changed since confirmation");
                self.api.send_message(
                    chat_id,
                    "更新情報が確認時から変わりました。更新は行いません。\
                     \nもう一度 /update から実行してください。",
                );
            }
            Err(e) => {
                println!("ota: manifest re-fetch failed: {e}");
                self.api.send_message(
                    chat_id,
                    "更新情報の取得に失敗しました。更新は行いません。\
                     \nもう一度 /update から実行してください。",
                );
            }
        }
    }

    /// 確認済みのfirmware更新を開始する。成功時はrebootして戻らない。
    ///
    /// 呼び出し時点でlong pollingのHTTPS接続が閉じていること(ヒープ制約、`ota.rs` 冒頭)。
    fn execute_ota_update(&self, chat_id: i64, manifest: &pc_remote_signing::OtaManifest) {
        let guard = self.power_lock.lock_ota();
        // 進捗表示用のメッセージを1つ立て、以降は editMessageText で書き換える。
        // 新しいメッセージを毎回送るとチャットが進捗で埋まるため。
        //
        // message_id が取れなくても更新は続ける(進捗が出ないだけ)。
        let progress_message_id = if chat_id != 0 {
            self.api.send_message_returning_id(
                chat_id,
                "firmware更新を開始します。完了すると自動でM5Stackを再起動します。",
            )
        } else {
            None
        };

        let result = self.run_ota_update(chat_id, progress_message_id, manifest);
        drop(guard);
        if chat_id != 0 {
            self.api.send_message(chat_id, &result);
        }
    }

    /// 進捗メッセージを `editMessageText` で書き換える。進捗バーと適用通知の
    /// 両方から使う共通 choke point (新しいメッセージは増やさない)。
    fn edit_progress_message(
        &self,
        chat_id: i64,
        message_id: i64,
        last_text: &mut String,
        text: String,
    ) {
        // Telegramは同一内容への editMessageText を400にするため、
        // 変化したときだけ送る。
        if text == *last_text {
            return;
        }
        // 失敗しても握り潰す。進捗表示のためにOTAを止めない。
        // `edit_message_text` の中でログは出る。
        //
        // 1回の通知にかかった時間を出す。通知の間はTLSハンドシェイクで
        // ダウンロードが止まるため、刻みを細かくしてよいかの判断材料になる
        // (`OTA_PROGRESS_STEP_PERCENT` を変えるときはこの値を見ること)。
        let started = std::time::Instant::now();
        self.api.edit_message_text(chat_id, message_id, &text);
        println!(
            "ota: progress notify took {}ms",
            started.elapsed().as_millis()
        );
        *last_text = text;
    }

    /// 検証済み `manifest` の版へOTAを実行する。
    /// 成功時は `restart()` で戻らない。
    fn run_ota_update(
        &self,
        chat_id: i64,
        progress_message_id: Option<i64>,
        manifest: &pc_remote_signing::OtaManifest,
    ) -> String {
        let pc_ip_address = self.settings.pc_ip_address();

        // 直前に送った本文。進捗バーと適用通知で別々に持つが、両者の文言自体を
        // 変えてある (`notify_stable::ota_applying_text` 参照) ため、
        // 段階が進んでも同一内容の400にならない。
        let mut last_progress_text = String::new();
        let mut last_applying_text = String::new();
        let mut on_progress = |manifest: &pc_remote_signing::OtaManifest, received: u64| {
            let Some(message_id) = progress_message_id else {
                return;
            };
            let text = notify_stable::ota_progress_text(&manifest.version, received, manifest.size);
            self.edit_progress_message(chat_id, message_id, &mut last_progress_text, text);
        };
        // 検証・書き込み完了の通知。同じメッセージを書き換える。
        // `edit_message_text` は応答を待つ同期POSTのため、戻った時点で送信済みで
        // あり、この後の `restart()` で欠けない。失敗してもM5Stackの再起動は止めない
        // (コールバックは戻り値を持たない契約)。
        let mut on_applying = |manifest: &pc_remote_signing::OtaManifest| {
            let Some(message_id) = progress_message_id else {
                return;
            };
            let text = notify_stable::ota_applying_text(&manifest.version);
            self.edit_progress_message(chat_id, message_id, &mut last_applying_text, text);
        };

        match crate::ota::run_ota_update(
            manifest,
            self.config.as_ref(),
            &pc_ip_address,
            &mut on_progress,
            &mut on_applying,
        ) {
            // 成功時は `restart()` で戻らないため、ここへは来ない。防御的に残す。
            Ok(()) => "更新が完了しました。M5Stackを再起動します。".to_string(),
            Err(e) => {
                // 詳細(espのエラー文言を含む)はシリアルログにだけ残し、Telegramへは
                // 接続先が混ざらない固定ラベルを返す。`user_message` のコメント参照。
                println!("ota: update failed: {e}");
                format!("firmware更新に失敗しました。\n{}", e.user_message())
            }
        }
    }
}
