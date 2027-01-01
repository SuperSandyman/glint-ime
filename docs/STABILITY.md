# 安定性不変条件と検証手順

Glint IME が入力中・停止時・読み込み失敗時に守るべき振る舞いをまとめます。
実装箇所とテストの対応、見落としやすい回帰の確認項目、未実装・未検証の範囲を分けて記載します。
設定値そのものの説明は [CONFIG.md](CONFIG.md)、配布物とライセンスの範囲は [LICENSE-POLICY.md](LICENSE-POLICY.md) を参照してください。

対象はこのリポジトリの Rust ワークスペースと Fcitx5 アドオンです。テスト名は `cargo test --workspace` で実行される単体・統合テスト、および隔離プロファイルで動かす Fcitx5 のスモークテストを指します。

## 1. 参考OSSの設計原則とライセンス

以下のプロジェクトは、公開されている設計メモやセキュリティ方針を読み、考え方を独立に整理して参考にしています。
コード、コメント、文書の文面はコピーしておらず、リポジトリにも取り込んでいません。

| プロジェクト | ライセンス | 参考にした設計上の考え方 | Glint との関係 |
| --- | --- | --- | --- |
| [Meltype](https://github.com/meltype/Meltype) | GPL-3.0-or-later | IME の判断を OS 非依存の Core に寄せ、フロントエンドは OS の事実を渡して結果を適用するだけにする。共有する辞書・学習データを守るため本体を 1 プロセスに置き、入力先プロセスには薄い層だけを置く。状態や分岐を増やさず、症状ごとの例外ではなく原因の処理を直す。パスワード等の保護入力では変換も学習もせず、ログに打鍵内容を残さない。学習データは端末内で確認・削除でき、旧版の設定や学習を読み違えない。 | 設計原則のみを参考にした。MIT で配布する Glint に GPL-3.0-or-later のコードや文面は持ち込まない。 |
| [Mozkey](https://github.com/koyasi777/mozkey)（[Mozc](https://github.com/google/mozc) 派生） | リポジトリの `LICENSE` は Mozc 由来の BSD-3-Clause（Google Inc.）。同梱・依存部品は `THIRD_PARTY_NOTICES.md` と各ライセンスに従う。 | 非同期の推論結果を世代と要求 ID で管理し、入力変更・期限切れ・フォーカス変更後の古い結果を表示や確定に使わない。表示済みの候補を遅れて届いた得点で並べ替えない。待機・キュー・推論・データ量を有限にし、停止時や失敗時は通常変換へ戻る。外部入力やモデル出力を信頼せず検証し、パスワード・シークレット等の文脈では文脈取得や永続学習を行わない。実行時に外部通信やテレメトリを持たないオフライン方針を、ソース・配布物・実機の検証限界とともに記録する。 | 設計原則と検証の考え方のみを参考にした。BSD-3-Clause のコードや文書もコピーせず、Mozc の辞書・モデル・実行ファイルは取り込んでいない。 |

Meltype の GPL-3.0-or-later と Glint の MIT License はコードの混在を許さないため、Meltype 側のソースや文面を参照実装として持ち込むことは今後も行いません。Mozkey 側も同様に、コードや文書をコピーせず、公開された不変条件の考え方をこのプロジェクトの用語で書き直しています。

## 2. 安定性不変条件・実装・テストの対応

### 2.1 UI イベントループを推論や永続化でブロックしない

**不変条件**

Fcitx5 のキー処理とタイマー処理は、ネイティブ推論・モデルのロード・辞書パックの検証・履歴ファイルの書き込みを待たない。キー入力は作業を有界キューに渡して即座に返し、結果は非ブロッキングの poll で取り出す。待機作業やアニメーションがないときはタイマーを止める。

**実装**

- `fcitx5/glint-ime/glint.cpp`: `keyEvent()` は `glint_session_key()` を呼び、`glint_session_poll()` は変換待ち・プレビュー待ち・グロー動作中だけ one-shot タイマーで回す。`onTimer()` は `try_recv` 相当の poll と期限確認だけを行い、アイドル時は `timer:idle-stop` でタイマーを解除する。
- `crates/glint-core/src/runtime.rs`: `ConversionRuntime` は専用スレッド `glint-conversion-worker` でアダプタを実行する。`Session::key()` は `submit()`、`Session::preview()` は live ジョブの `enqueue()`、`Session::poll()` は `try_recv()` で結果を回収する。
- `crates/glint-mitsume/src/lib.rs`: 共有ライブラリとモデルはワーカースレッドで初回変換時に `dlopen`/open する。UI スレッドから直接呼ばない。
- `crates/glint-ffi/src/integrated.rs`: 辞書パックは `glint_dictionary_preload()` などで `spawn_loader()` を使い、世代トークンで古いローダーをキャンセルする。実行スロットは 1 つに限定し、置き換え時の `glint_dictionary_free()` はローダー完了を待たない。`glint_dictionary_shutdown()` だけがローダースレッドを join する。
- `crates/glint-core/src/runtime.rs`: `ConversionRuntime::Drop` はワーカーを join せず、停止フラグとキャンセルだけを立てて即座に戻る。イベントループを終了する経路で長時間推論を待たない。明示的な `shutdown()` だけが現在の推論完了を待つ。
- `crates/glint-core/src/history.rs`, `crates/glint-history/src/store.rs`: 履歴の書き込みは `AsyncHistory` の専用スレッドへ `try_send` し、入力スレッドはファイルの serialize/fsync/rename を待たない。書き手は履歴ファイルごとに共有してプロセス内で再利用し、最後のセッション破棄時も `join` や `fsync` を待たずに送信側だけを閉じる。明示的な `save()` / `flush()` / `shutdown()` が永続化を待つ。

**テスト**

- `fcitx5/glint-ime/testdriver.cpp` の `stageSelectPreview` / `stageLiteral`: キー応答が 100 ms を超えた場合に失敗し、`GLINT_TEST_KEY_RETURN_MS` を出力する。`scripts/check-fcitx5` が `GLINT_TEST_LONG_INPUT=PASS` などを確認する。
- `crates/glint-ffi/src/lib.rs` の `long_literal_input_and_idle_escape_passthrough`: URL の各打鍵と長い入力でキー処理時間を測り、アイドル時の Escape 透過も確認する。
- `crates/glint-core/src/runtime.rs` の `worker_processes_job_without_blocking_submit`: submit が戻り、別スレッドで処理されることを確認する。
- `crates/glint-history/tests/history_tests.rs` の `async_writer_is_non_blocking_flushes_and_persists`、`async_drop_is_non_blocking_and_preserves_queued_records`: キューへの投入と破棄が fsync/join を待たず、flush/shutdown で永続化されることを確認する。
- `crates/glint-core/src/history.rs` の `last_session_drop_is_non_blocking_and_records_survive_without_duplicate_writer`: 最後のセッション破棄がブロックせず、同一ファイルに重複ライタを作らず記録が残ることを確認する。
- `crates/glint-core/src/runtime.rs` の `drop_is_non_blocking_while_inference_is_running`、`crates/glint-core/tests/stability.rs` の `session_drop_is_non_blocking_while_conversion_runs`: 長時間推論中の Drop がイベントループを待たせないことを確認する。
- `crates/glint-ffi/src/integrated.rs` の `dropping_packs_does_not_wait_for_loader`: ローダー実行中に旧パックを破棄しても UI 側の破棄が待たないことを確認する。

### 2.2 期限・キャンセル・古い世代の破棄

**不変条件**

入力の変更、Backspace、キャンセル、保護入力への切替、変換期限の超過によって、前の世代の変換結果は候補・preedit・確定・履歴へ反映されない。プレビューや明示変換が複数並んでも、表示できるのは現在の入力に対応する最新の有効な結果だけである。期限切れは UI 側で先にフォールバックへ切り替え、後から届いた結果を捨てる。

**実装**

- `crates/glint-core/src/scheduler.rs`: `Scheduler::begin()` が単調増加の世代を発行し、実行中の要求メタデータと期限を管理する。`accept()` は `Stale`（世代不一致）、`Unknown`（消えた要求）、`Expired`（期限超過）を返し、`invalidate()` と `prune_expired()` が古い要求を落とす。
- `crates/glint-core/src/runtime.rs`: `Work::valid()` が世代シリアルと `budget_ms` の両方を確認する。新しい投入や `cancel()` は `current` を 0 にして待機中の作業も無効化する。`worker_loop()` は補正前・各リクエスト前・結果送信前に有効性を確認し、無効なら `DeadlineExceeded` を返す。
- `crates/glint-core/src/engine.rs`: `key()` の文字追加・Backspace・キャンセル等が `invalidate_pending()` を呼ぶ。`tick()` は期限超過時に期限切れ結果を破棄してかな/原文フォールバックを即座に提示する。`apply_result()` は `RejectReason` ごとに古い結果を捨て、`EVENT_STALE_DISCARDED` を返す。
- `crates/glint-core/src/session.rs`: `key()` で世代が変わって新しいジョブがない場合は `runtime.cancel()` を呼ぶ。`poll()` は `engine.tick()` がイベントを返したら実行中の作業をキャンセルし、`runtime.try_recv()` の結果を `engine.apply_result()` に渡す。`commit_selected()`、`set_mode()`、`set_context()`、`set_protected()`、`reset()` でも世代・保護・文脈の変化に応じて進行中の作業をキャンセルする。
- `crates/glint-core/src/engine.rs`: `set_context()` は文脈が変わった時点で古い文脈の保留結果を破棄し、`set_mode()` は Off/Direct への切替で隠れた composition と進行中結果を消去する。`reset()` は保護/直接入力では状態を破棄し、通常入力では未確定文字列の確定結果だけを返して保留結果を無効化する。
- `crates/glint-ffi/src/integrated.rs`: 共有モデルの待機列は `Work` の有効性を見て、無効な要求を評価せず返す。待機中は 3 ms ごとに再確認し、新しい入力や明示変換を優先する。
- `fcitx5/glint-ime/glint.cpp`: 候補クリックの `selectAndCommit()` は `glint_session_generation()` とクリック時の世代を照合し、ずれていれば確定しない。
- `crates/glint-core/src/config.rs`: `conversion.deadline_ms` は 10〜10000 ms に制限され、既定は 250 ms。値を外すと警告付きで既定値になる。

**テスト**

- `crates/glint-core/src/scheduler.rs`: `stale_and_expired_results_are_rejected`, `bounded_queue_drops_oldest`, `invalidate_marks_previous_generation_stale`, `prune_expired_removes_old_jobs`。
- `crates/glint-core/src/engine.rs`: `preview_skips_partial_romaji_and_rejects_stale_results`, `failure_and_expiry_fall_back_to_kana_and_raw`, `expired_result_discarded_and_fallback_applied`, `stale_generation_result_discarded_after_typing_continues`, `cancel_restores_original_raw_preedit`。
- `crates/glint-core/tests/stability.rs`: `deterministic_random_key_sequences_never_panic_and_settle`, `out_of_order_new_generation_wins_and_old_result_is_not_committed`, `delayed_result_after_cancel_is_not_applied_or_committed`, `delayed_result_after_reset_is_not_applied_or_committed`, `delayed_result_after_protected_is_not_applied_or_committed`, `delayed_result_after_context_focus_switch_is_not_applied_or_committed`, `delayed_result_after_direct_mode_switch_is_not_applied_or_committed`, `deadline_expiry_falls_back_and_discards_late_result`, `reset_commits_preedit_and_invalidates_pending_results`。
- `crates/glint-ffi/src/lib.rs`: `stale_result_discarded_after_typing_continues_ffi`, `c_abi_flow_falls_back_without_assets_and_cancel_restores_raw`。
- `crates/glint-ffi/src/integrated.rs`: `waiting_inference_skips_stale_work_and_prefers_explicit_then_newest`。
- `fcitx5/glint-ime/testdriver.cpp` のプレビュー・途中編集・フォーカス移動の各ステージと `scripts/check-fcitx5` の `GLINT_TEST_MID_EDIT=PASS` など。

### 2.3 有界キューと資源上限

**不変条件**

入力から変換・履歴・辞書・テーマへ至る経路には大きな入力を制限し、キューやメタデータが無制限に増えないようにする。上限に達したときは古い作業や記録を落とし、落としたことを警告または計数で観測できるようにする。

**実装上の上限**

| 対象 | 上限と挙動 | 実装 |
| --- | --- | --- |
| 変換リクエスト待ち | セッションごとに 16 件。Scheduler のメタデータも 16 件で、溢れた oldest を捨てる。live プレビューは最新 1 件だけ残す。 | `session.rs` の `queue_capacity = 16`、`scheduler.rs` の `queue_capacity`、`runtime.rs` の `enqueue()` |
| 変換結果の回収 | `try_recv()` で UI poll が空にする。ジョブ側は期限と世代で無効化する。 | `runtime.rs` の `try_recv()` / `Work` |
| 文字入力 | 生のローマ字は 256 バイトまで。制御文字は拒否。 | `romaji.rs` の `Composer::push_char()`、`glint-ffi` の `rebuild_raw()` |
| 候補・プレビュー・文脈 | `max_candidates` は 1〜16、`preview_count` は 0〜8、`preview_delay_ms` は 10〜500、`context_chars` は最大 200（既定 40）。候補は `truncate()` する。 | `config.rs`、`engine.rs` の `set_context()` / `assemble_candidates()`、`glint.cpp` の `kMaxPageSize` |
| 履歴 | 設定上の件数は 1〜100000。`glint-history` の既定ファイル上限は 4 MiB、読み込みガードは 64 MiB、1 フィールド 1024 文字。非同期キューは Glint から 128 件で投入し、満杯時は `DroppedQueueFull` 警告を出す。 | `config.rs`、`history.rs`、`glint-history/src/{types,store,storage}.rs` |
| 辞書・辞書パック | 既定で 2,000,000 行、1 ファイル 256 MiB、1 行 64 KiB。manifest の各ファイルはサイズと SHA-256 を照合し、TSV は重複・スキーマ・UTF-8 を検査する。読み込み時は検証済みパックごとに 1 つの UTF-8 バッファと添字にまとめる。 | `glint-dict/src/entry.rs` の `Limits`、`store.rs` の `verify_pack_dir()`、`glint-ffi/src/integrated.rs` の `Index` |
| テーマ | 1 ファイル 32 KiB、パック最大 64、色 32、ID 64 文字、グロー時間 120〜180 ms、強度 0〜0.35。 | `glint-theme/src/spec.rs` |
| 間隔・タイマー | 変換の期限は最大 10 秒。Fcitx の poll は変換待ち時 5 ms、グローは約 16 ms で、待機がなくなれば止める。 | `config.rs`、`glint.cpp` の `kPollIntervalUsec` / `kGlowFrameUsec` |

**テスト**

- `crates/glint-core/src/runtime.rs` の `bounded_queue_drops_oldest_job` は投入がブロックしないことを確認する。キューから古いジョブを落とす仕様そのものは `scheduler.rs` の `bounded_queue_drops_oldest` と `queue_len()` で確認する。
- `crates/glint-history/tests/history_tests.rs`: `capacity_limit_evicts_lowest_scored_entries_and_zero_capacity_skips`, `storage_limit_is_reported_as_error_and_warning_without_partial_state`, `invalid_inputs_and_configs_are_rejected`。
- `crates/glint-dict/tests/w4_dict.rs`: `tsv_rejects_bad_schema_utf8_and_limits`, `manifest_and_import_pack_atomic` の上限ケース、`invalid_or_tampered_packs_are_rejected_without_state_change`。
- `crates/glint-core/src/config.rs`: `clamps_bad_values_and_records_warnings`。
- `crates/glint-core/src/engine.rs`: `selected_surface_is_promoted_before_truncation_unless_disabled`。
- `crates/glint-theme/tests/theme_tests.rs`: `theme_spec_fixtures_parse_validate_and_reject_invalid_inputs`, `glow_envelope_animation_disable_and_reduce_motion_respected`。

**境界の補足**

結果を受け取る `mpsc::channel` は標準ライブラリの非同期チャネルで、受信側が poll しない間の結果件数に専用の上限はありません。また `ReplaceAdapter` コマンドはジョブ件数の上限計算に含めず、複数セッションをまとめた待機総数にもプロセス全体の上限は設けていません。これらは未検証項目（5 章）として扱います。

### 2.4 パニック・ワーカー停止時の安全なフォールバック

**不変条件**

変換バックエンドが未導入・ロード失敗・パニック・期限超過・ワーカー異常を起こしても、IME は入力を失わず、辞書候補・かな・原文の範囲で候補を提示する。候補の自動確定は行わず、ユーザーの選択または明示確定を待つ。C ABI の境界ではパニックを外へ出さず、エラーコードや NULL に変換する。

**実装**

- `crates/glint-ffi/src/lib.rs`: エクスポート関数は `catch_ptr()` / `catch_int()` / `catch_unwind()` で境界パニックを `NULL` または `-GLINT_ERR_PANIC` に変換する。`NULL` セッションや不正な文字列もエラーコードで返す。グローバル状態のロックは `lock_unpoisoned()` で poison を回収して継続する。
- `crates/glint-ffi/src/integrated.rs`: 共有 Mitsume の変換・補正は `MutexGuard` の内側で `catch_unwind()` して panic を `ConversionError::Failed` に変換し、guard を unwind させず poison を残さない。辞書ローダーの panic もスレッド内で捕捉し、モデル・ローダーの失敗後も後続の変換／再読込を継続できる。
- `crates/glint-core/src/runtime.rs`: ワーカーは `adapter.correct()` と `adapter.convert_pending()` を `catch_unwind()` で包み、パニックを `ConversionError::Failed("adapter panicked")` として結果に残す。ワーカーが異常終了した場合は `worker_finished()` が実行中・待機中のジョブへ失敗結果を返してキューを空にし、以後の投入は worker unavailable の失敗結果で即座に返す。スレッド生成に失敗した場合も同様にキューを残さず、期限確認によるフォールバックが働く。
- `crates/glint-core/src/engine.rs`: `assemble_candidates()` と `fallback_candidates()` が辞書候補、かな、別表記の「ん」、原文 literal を組み立てて `max_candidates` に切り詰める。変換失敗・期限切れ・利用不可は `last_fallback_reason()` に理由を残し、`EVENT_FALLBACK` を返す。`finish_selection()` はユーザーの選択・確定がなければ確定しない。
- `crates/glint-mitsume/src/lib.rs`: ライブラリやモデルディレクトリが空・不存在・`dlopen` 失敗・シンボル不足・open 失敗なら `ConversionError::Unavailable` を返し、プロセスを落とさない。
- `crates/glint-core/src/session.rs`: 同期キー処理で発生したフォールバックイベントは `pending_events` に保持し、次の `poll()` で UI に必ず渡す。

**テスト**

- `crates/glint-ffi/src/lib.rs`: `null_session_is_handled_without_panic`, `version_and_error_strings`, `c_abi_flow_falls_back_without_assets_and_cancel_restores_raw`, `protected_blocks_composition_and_history_ffi`。
- `crates/glint-ffi/src/integrated.rs`: `model_panic_inside_lock_is_caught_and_next_conversion_recovers`, `dictionary_loader_cancel_and_panic_are_contained`, `dictionary_shutdown_and_reload_are_safe`。
- `crates/glint-core/src/runtime.rs`: `adapter_panic_does_not_kill_worker_for_next_job`, `worker_spawn_failure_never_leaves_jobs_queued`, `worker_death_drains_queue_and_subsequent_jobs_fail_fast`。
- `crates/glint-mitsume/src/lib.rs`: `missing_library_returns_unavailable_and_no_panic`, `missing_model_directory_returns_unavailable`。
- `crates/glint-core/src/session.rs`: `unavailable_backend_falls_back_within_poll`, `session_runs_conversion_on_worker_and_never_auto_commits`。
- `crates/glint-core/src/engine.rs`: `failure_and_expiry_fall_back_to_kana_and_raw`, `expired_result_discarded_and_fallback_applied`, `alternate_n_reading_remains_selectable`。
- `scripts/check` のフォールバック付き CLI/FFI スモーク、および `scripts/check-fcitx5` の資産なしフォールバック経路。

### 2.5 フォーカス・保護入力・履歴停止

**不変条件**

入力コンテキストごとに未確定状態を持ち、フォーカス移動で別の欄の未確定入力や保護入力欄の内容が混ざらない。パスワード・機密欄と判定された入力ではキーを消費せず、preedit・候補・変換待ちを破棄し、履歴の記録も参照も行わない。通常入力でも履歴へ記録するのはユーザーが明示的に選択したかな変換だけで、自動確定や保護入力は記録しない。

**実装**

- `fcitx5/glint-ime/glint.cpp`: `states_` が `InputContext` ごとに `GlintSession` を持つ。`onFocusOut()` はパネルを隠して preedit を保持し、`onFocusIn()` はセッションの状態を再表示する。`reset()` は FocusOut なら保持、それ以外はフォーカス中の通常入力に限り確定してからセッションを空にする。`deactivate()` も FocusOut は保持し、入力メソッド切替では確定する。
- `fcitx5/glint-ime/glint.cpp`: `isSensitive()` は `CapabilityFlag::PasswordOrSensitive` を見る。`InputContextCapabilityAboutToChange` を `PreInputMethod` で監視し、機密フラグが付く前に未確定 preedit を破棄する。`keyEvent()`・`activate()`・`deactivate()`・`onCapabilityChanged()` でも保護状態を同期する。
- `crates/glint-core/src/engine.rs`: `set_protected(true)` は `scheduler.invalidate()`、pending 破棄、Composer・候補・確定待ち・変換状態のクリア、モードを Off にする。保護中のキーは `handled: false` で透過し、切替キーも消費しない。`rank_history()` と `finish_selection()` は保護中に履歴を参照・記録しない。
- `crates/glint-core/src/session.rs`: 保護切替時に `runtime.cancel()` を呼ぶ。`glint_session_set_protected` は編集カーソルもリセットする。
- `crates/glint-core/src/history.rs`, `crates/glint-history/src/store.rs`: `sensitive`/保護中の記録・参照をスキップする。履歴は明示選択（`CommitKind::ExplicitSelection` / `CorrectionExplicitSelection`）だけを許可し、自動確定を拒否する。誤補正の履歴は `typo:` 接頭辞で通常の読みと分離する。無効設定では記録・参照をせず、既存ファイルも変更しない。

**テスト**

- `crates/glint-core/src/engine.rs`: `direct_and_protected_modes_pass_through`, `history_records_explicit_commit_and_skips_protected`, `low_confidence_keeps_original_high_prefers_correction_without_auto_commit`, `cancel_restores_original_raw_preedit`。
- `crates/glint-ffi/src/lib.rs`: `protected_and_switch_key_abi`, `protected_blocks_composition_and_history_ffi`, `stale_result_discarded_after_typing_continues_ffi`。
- `crates/glint-history/tests/history_tests.rs`: `sensitive_input_skips_record_and_reference`, `corrections_are_recorded_only_on_explicit_selection_and_automatic_is_never_recorded`, `learning_off_stops_recording_and_lookup_without_touching_file`。
- `crates/glint-core/src/history.rs`: `disabled_and_sensitive_skip_record_and_read`。
- `crates/glint-typo/tests/safety_gate.rs`: `protected_and_sensitive_inputs_stop_correction`。
- `fcitx5/glint-ime/testdriver.cpp` の `stageProtected` / `stageFocus` と `scripts/check-fcitx5` の `GLINT_TEST_PROTECTED=PASS`, `GLINT_TEST_FOCUS_KEEP=PASS`, `GLINT_ADDON_DIAG=protected:on/off` など。

### 2.6 モデル・辞書・履歴などの検証とロード失敗時の挙動

**不変条件**

外部ファイルや設定を信頼せず、サイズ・スキーマ・名前・ハッシュ・範囲を検証してから使う。壊れたファイルや未導入の資産は IME 全体を起動不能にせず、その機能だけを無効化して入力・フォールバックを継続する。破壊的な更新は一時ファイルや検証済みディレクトリの rename を使い、途中状態を残さない。

| 対象 | 検証内容 | ロード失敗・破損時の挙動 | 実装とテスト |
| --- | --- | --- | --- |
| 設定 | TOML の構文、未知キーの警告、数値範囲の clamp、切替キーの重複・修飾キーなしを除去 | ファイルなしは既定値。`glint_session_new` は構文エラーで NULL、`glint_session_reload_config` は `GLINT_ERR_CONFIG` を返して以前の設定を維持 | `config.rs`, `glint-ffi/src/lib.rs` の `sanitize_config` / `reload_config`。`parses_full_config`, `clamps_bad_values_and_records_warnings`, `syntax_error_is_reported`, `config_reload_abi_keeps_old_config_on_error`, `switch_key_sanitization_conflict_and_reload` |
| Mitsume モデル | ライブラリ・モデルディレクトリの存在、共有ライブラリの open とシンボル取得、候補件数と空文字列の除外、limit の 1〜16 clamp、CPU のみ (`device_mode = 1`) | 未導入・open 失敗・シンボル不足・変換エラーは `Unavailable`/`Failed` として Core のフォールバックへ戻る。モデル設定変更時はアダプタを差し替える | `glint-mitsume/src/lib.rs`, `glint-ffi/src/lib.rs` の `glint_session_reload_config`, `glint-ffi/src/integrated.rs` の `Backend`。`model_id_maps_to_model_directory_name`, `resolve_for_honours_explicit_overrides_before_model_id`, `missing_library_returns_unavailable_and_no_panic`, `missing_model_directory_returns_unavailable`, `c_abi_flow_falls_back_without_assets_and_cancel_restores_raw`, `same_model_is_shared_only_for_matching_runtime_options` |
| 誤タイプ補正モデル | 閾値が有限かつ 0〜1 で `show <= auto`、JSON 辞書とモデルの構文、特徴量名の一致、既定の固定 SHA-256 | ファイルなし・検証失敗・ハッシュ不一致なら補正を無効化し、通常変換を継続する。エラーは一般的なログに留める | `glint-typo/src/lib.rs`, `glint-ffi/src/integrated.rs` の `corrector`。`default_thresholds_match_contract`, `model_sha256_verification`, `three_tier_gate_prefers_never_auto_commits`, `protected_and_sensitive_inputs_stop_correction` |
| 辞書パック | `manifest.json` の strict JSON と schema_version、pack_id/version/ファイル名の安全文字、列挙ファイルのサイズと SHA-256、`entries.tsv` の UTF-8/スキーマ/上限/重複/名前空間、state.json の strict JSON とスキーマ、rollback 前 state とパックの再検証 | `glint-dict` の `Dictionary::load` は不正パックでエラーを返す。実行中の `glint-ffi` は state が不正なら空 state にし、パックごとの検証失敗をログしてそのパックを無視する。ユーザー辞書の失敗はユーザー層だけ空にし、パックは読み込む | `glint-dict/src/{store,manifest,state,mozc,entry,validate}.rs`, `glint-ffi/src/integrated.rs` の `packs` / `load_dictionary`。`invalid_or_tampered_packs_are_rejected_without_state_change`, `rollback_restores_previous_and_rejects_bad_previous`, `user_dictionary_separated_and_corruption_isolated`, `corrupt_state_json_is_rejected_without_mutation`, `import_pack_dir_verifies_and_installs_atomically`, `mozc_importer_converts_fixture_and_rejects_malformed_input`, `user_state_schema_roundtrip` |
| 辞書の書き込み | 一時ディレクトリでの検証後 rename、state 更新は前回スナップショット先行、ファイル fsync とディレクトリ fsync | 失敗時は一時ファイルを削除し、元のファイルや state を壊さない。失敗時に古い state は有効なまま残る | `glint-dict/src/store.rs` の `atomic_write` / `save_state_with_previous`。`manifest_and_import_pack_atomic`, `atomic_write_replaces_without_leftover_temps` |
| 履歴 | JSONL の全行パース、schema_version、フィールド型と長さ、エントリ上限、ファイルサイズ上限、書き込みの一時ファイル + fsync + rename + ディレクトリ fsync、プロセス間ロック | 不正な行が 1 つでもあればファイル全体を `history.jsonl.corrupt`（連番付き）へ隔離し、空の履歴で再初期化する。上限超過はエラー警告を返し、途中状態を残さない。open 自体に失敗したら履歴を無効化して入力を継続する | `glint-history/src/{store,storage,types}.rs`, `glint-core/src/history.rs`。`corrupt_files_are_quarantined_and_safe_initialized`, `storage_limit_is_reported_as_error_and_warning_without_partial_state`, `leftover_temp_files_are_ignored_and_never_leave_tmp_after_writes`, `concurrent_records_and_reopen_are_consistent`, `atomic_write_stages_temp_then_renames`, `atomic_write_failure_keeps_destination_and_removes_temp`, `corrupt_file_is_quarantined_and_reset`（Core 側） |
| テーマ | strict TOML、未知キー拒否、ファイル容量・パック数・色数・ID 長、色形式、グロー範囲、安全でないディレクトリの拒否 | 不正・不存在のテーマは理由付きで組み込み Breeze にフォールバックし、入力状態・候補順位・キー処理を変えない。エクスポートは決定的で既存ファイルを壊さない | `glint-theme/src/{spec,manager,provider,system,export}.rs`。`invalid_or_missing_theme_selection_falls_back_to_breeze_with_reason`, `provider_and_manager_handle_unsafe_or_broken_theme_directories_safely`, `export_fcitx5_classicui_is_isolated_deterministic_and_idempotent`, `theme_switching_does_not_change_input_state_candidate_ranking_or_key_handling` |

### 2.7 オフライン動作と秘密・入力内容の非漏えい

**不変条件**

実行時の Glint は外部ネットワークへ接続しない。入力内容や文脈をテレメトリ・更新確認・クラッシュ送信・ログへ出さない。保護入力の打鍵は変換・履歴・診断へ残さない。外部のモデル・辞書・履歴はローカルに置かれ、配布物へ同梱しない。

**実装と確認できる範囲**

- Rust ワークスペースの依存は `serde`、`serde_json`、`toml`、`toml_edit`、`sha2`、`unicode-normalization` とパス依存クレートだけで、HTTP・ソケット・クラウドクライアントの依存や呼び出しはソース内にない。Cargo の取得はビルド時であり、実行時通信とは区別する。
- `glint-mitsume/src/lib.rs`: ローカルの `libmitsume_ggml.so` を `dlopen` して CPU 推論するだけで、Python ブリッジや HTTP サーバーを起動しない。モデル識別子はディレクトリ名解決に使い、取得処理はしない。
- `glint-ffi/src/integrated.rs` / `glint-dict` / `glint-history`: 辞書・履歴・テーマ・設定は XDG のローカルパスだけを読み書きする。テーマのエクスポートはローカルの Fcitx5 設定ディレクトリへ書く。
- ログ: `glint-ffi` の設定エラーはパスと行番号、辞書・履歴の失敗は一般的なメッセージやパック ID/バージョンに留め、入力文字列や文脈を出さない。`glint.cpp` の `GLINT_ADDON_DIAG` は件数・状態・固定ラベル・テーマ出力先などで、preedit 本文は出さない。CLI の標準出力は利用者が明示的に実行したローカル操作の結果であり、常駐 IME のログではない。
- 保護入力: パスワード・機密欄ではキーをクライアントへ透過し、変換待ちと preedit を破棄し、履歴の記録と参照を止める。履歴ファイルの書き込みは明示選択のみで、`sensitive` と保護フラグを二重に確認する。
- テスト: `sensitive_input_skips_record_and_reference`, `protected_and_sensitive_inputs_stop_correction`, `protected_blocks_composition_and_history_ffi`, `protected_and_switch_key_abi`, `fcitx5` の `GLINT_TEST_PROTECTED=PASS`。`scripts/check-fcitx5` は隔離した HOME/XDG/DBus でテストを動かし、ホストの Fcitx5 設定を変更しない。

**確認できていないこと**

- 実行時 egress を OS のネットワーク名前空間やファイアウォールで遮断して確認するテスト、ネットワーク API 名を機械的に走査するスクリプトはこのリポジトリにない。オフライン性はソース・依存・ローカル推論の設計に基づく確認であり、OS 層の強制保証ではない。
- 履歴 `history.jsonl` はローカルに平文で保存する。パスワード等は除外するが、ファイルの暗号化や権限設定・バックアップからの削除は OS のユーザー権限とファイルシステムに依存する。
- ログに実際の入力内容が混入しないことはソース確認と合成データのテストによるもので、長期的なログ収集物の監査は行っていない。
- Fcitx5 側の保護判定はクライアントが通知する `PasswordOrSensitive` に依存する。通知しないアプリでは保護入力と判定できない。隔離スモークは `testfrontend` でフラグを模擬しており、実アプリのパスワード欄や Wayland コンポジター上での自動検証ではない。

## 3. 安定性回帰チェックリスト

変更前後のレビューと PR 確認で、少なくとも次を確認してください。

### 3.1 見落としやすい回帰

- [ ] UI スレッド（Fcitx のキー処理・タイマー）から推論、`dlopen`、辞書パック検証、履歴の読み書き、大きな設定・辞書・テーマの同期読み込みを新たに呼んでいないか。
- [ ] 入力変更・Backspace・キャンセル・モード切替・保護切替・フォーカス移動のどの経路でも世代またはキャンセルが更新され、古い結果が確定・preedit・履歴へ届かないか。
- [ ] 期限超過時に UI 側で即座にフォールバックし、後から届いた結果が候補を入れ替えたり確定したりしないか。
- [ ] 要求キュー、待機メタデータ、結果チャネル、設定リロード時のアダプタ差し替え、複数セッションの共有モデル待機に新しい無制限の増加経路を追加していないか。上限を増やす場合は理由とテストを添えたか。
- [ ] プレビューが live ジョブを置き換えても、明示変換や確定済み表示を壊さず、プレビュー結果が確定に使われないか。
- [ ] ワーカーのパニック、スレッド生成失敗、モデル・辞書のロード失敗、破損ファイルでプロセスが落ちず、かな・原文・辞書候補のフォールバックが返るか。
- [ ] C ABI の新しいエクスポート関数が `catch_unwind` で包まれ、NULL・不正ポインタ・不正 UTF-8・巨大サイズを安全に扱うか。
- [ ] 保護入力の入口（キーごとの機密判定、`CapabilityAboutToChange`、activate/deactivate、フォーカス移動、IM 切替）すべてで preedit をクリアし、クライアントへキーを透過し、履歴の読み書きを止めているか。機密欄へ未確定文字を commit しうる経路がないか。
- [ ] 保護入力から通常入力へ戻ったときにモード・カーソル・候補表示が正しく復帰し、前のセッションの入力や別コンテキストの preedit が混ざらないか。
- [ ] 設定のライブリロードが失敗したとき以前の設定・辞書・アダプタ・テーマを維持し、成功時も部分的な状態にならないか。設定の未知キー・範囲外・重複切替キーが警告され、入力キーを飲み込まないか。
- [ ] 辞書パックの名前・パス・サイズ・ハッシュ・スキーマ・重複・名前空間を検証してから使っているか。異常なパックや state が既存の有効なパックを巻き込んで壊さないか。
- [ ] 履歴の破損隔離、上限、原子保存、同時アクセス、非同期キュー満杯時の取り扱いが保たれ、感度の高い入力が記録・参照されないか。
- [ ] テーマ切替やグロー設定が入力状態、候補順位、キー処理、変換期限に影響しないか。アニメーション無効・動きの抑制時にタイマーが止まるか。
- [ ] 新しい依存クレート・外部コマンド・環境変数・ログ出力がネットワーク通信、更新確認、入力内容の出力を持ち込んでいないか。
- [ ] 数値設定に NaN・無限大・極端な値が渡されたとき、クランプや検証で安全側に倒れるか。
- [ ] 文書やコメントの主張が、実装済みの保証と未検証の限界を混同していないか。

### 3.2 今後の変更レビュー観点

- 変更した不変条件ごとに、実装箇所・失敗経路・回帰テスト・文書の対応をセットで更新する。テストを緩めるのではなく、負のケース（期限切れ、古い世代、破損ファイル、保護入力、資産なし）を追加する。
- 非同期処理を追加・変更するときは、要求の所有者（セッション、入力コンテキスト、共有モデル）、世代・キャンセル・期限の検査位置、結果の適用条件、停止時の join とキャンセルの関係を先に決める。
- ローカルファイルを読む新しい経路は、容量・行数・スキーマ・ハッシュ・パス安全を決め、失敗時にどの機能だけを無効化するかを明記する。読み込みを UI スレッドで行う場合は、その理由と最大ブロック時間の見積もりを示す。
- セキュリティやプライバシーに関わる変更は、影響する境界（入力経路、保護判定、ログ、履歴、辞書、モデル、設定）を列挙し、合成データで遷移（通常→保護→通常、フォーカス移動、入力途中のキャンセル）を確認する。
- 検証結果は「ソース上の設計」「単体・結合テスト」「隔離 Fcitx5 スモーク」「実資産・実アプリでの実行」を分けて記録する。実行していない環境や資産を合格扱いしない。
- 参考OSSの設計を調べる場合は、コードや文面を転記せず、ライセンスと帰属を確認して、独立した要約と自プロジェクトのテスト可能な不変条件へ落とす。GPL 系のコードを MIT 側へ混入させる変更は行わない。

## 4. 検証手順

開発環境では、リポジトリの Nix シェルから次を実行します。

```sh
./scripts/nix.sh develop .#fcitx5 -c ./scripts/check
./scripts/nix.sh develop .#fcitx5 -c ./scripts/check-fcitx5
```

- `scripts/check`: Rust ワークスペースのビルドとテスト、CLI のローマ字・フォールバック・FFI セルフテスト・テーマ出力、`scripts/check-settings`、必須ファイル（`docs/STABILITY.md` を含む）の存在確認。
- `scripts/check-fcitx5`: 一時 HOME/XDG/DBus で Fcitx5 を起動し、アドオンの読み込み、キー応答時間、途中編集、literal 入力、切替、保護入力、フォーカス間の preedit 保持、設定リロード、テーマ出力、動き抑制時のグロー停止を確認する。ホストの Fcitx5 設定は変更しない。
- Mitsume の実資産を使う確認は `GLINT_MITSUME_LIB` と `GLINT_MITSUME_MODEL` を指すか、`scripts/asset-env.sh` が `artifacts/assets` から設定した値に任せる。資産がない場合は `real_mitsume_nano_conversion_when_assets_present` が `GLINT_MITSUME_REAL_TEST=SKIPPED` を明示し、`scripts/check` も実変換を合格扱いしない。

この文書は不変条件と検証の対応表であり、テストを実行した記録そのものではありません。実行した環境・資産・結果は変更の報告に別途残してください。

## 5. 未実装・未検証の範囲

以下は現時点で実装していないか、自動テストで確認できていない項目です。制約として扱い、必要になったら実装または検証を追加します。

- **ネイティブ推論の強制中断**: 実行中の `libmitsume_ggml` の関数を期限切れで中断する仕組みはない。UI 側は `tick()` でフォールバックを表示し、ワーカーは次のリクエストや結果適用の前に有効性を確認する。`Session` / `ConversionRuntime` の Drop は非ブロッキングなので UI 終了時に推論完了を待たないが、ネイティブ関数が永久に戻らない場合は作業スレッドとモデルが占有されたまま残り、明示的な `shutdown()` はその完了を待つ。プロセスの強制終了以外で回復する経路は未実装。
- **グローバルな資源上限**: 結果チャネルの未受信結果、`ReplaceAdapter` コマンド、複数の `GlintSession` をまたぐ共有モデルの待機者数には、プロセス全体の専用上限がない。多セッション・高負荷時の上限は未検証。
- **コールドスタートの同期読み込み**: Fcitx 起動時は辞書パックを背景ロードするが、初回の `GlintSession` 作成では設定・ユーザー辞書・state・履歴の open・（存在すれば）誤補正モデルの読み込みなど同期処理がある。大きなファイルや破損ファイルでの初回キー遅延は測定していない。単独の `glint_session_new` では辞書パックの読み込みが同期になる経路もある。
- **実行時ネットワークの強制検証**: ソースと依存にネットワーク API がないことを確認しているが、インストール済みアドオンの実行時ソケットを隔離環境で監視するテストや、禁止 API の静的走査は未整備。ループバックや同一ユーザー権限の別プロセスに対する sandbox は持たない。
- **検証データ量と耐久性**: 変換キュー溢れ・長時間連続入力・多数セッション・ワーカー停止中のアンロード・破損辞書パックの大規模データについて、ファズテスト、負荷テスト、サニタイザ実行の記録はない。今回の範囲では既存のフィクスチャと単体・結合テストのみ確認している。
- **辞書パック読み込みの差**: ライブラリの `Dictionary::load` は有効パックの検証失敗で全体エラーになる一方、Fcitx 実行中の `glint-ffi` は不正パックをログして個別に無視する。この違いを利用者向け UI でどう通知するかは未整備で、Fcitx スモークでも破損パックの表示は確認していない。
- **Mitsume モデルの完全性**: 誤タイプ補正モデルは固定 SHA-256 を検証するが、Mitsume の共有ライブラリとモデルファイルについては存在・open の確認に留まり、ハッシュや配布元の照合は行っていない。実資産での変換・待ち時間は資産がない環境ではスキップされる。
- **実アプリ・Wayland での保護とフォーカス**: 保護入力の隔離テストはテストフロントエンドの機能フラグを使う。実アプリのパスワード欄、クライアント側 preedit を提供しないアプリ、Wayland input-method-v1 のインラインパネル、実コンポジターでのフォーカス移動は自動テストの対象外。クライアントが `PasswordOrSensitive` を通知しない場合は保護判定できない。
- **履歴の保存保護**: 履歴は平文のローカル JSONL で、暗号化・安全な消去・バックアップからの除外は実装していない。パスワード等の保護入力は記録・参照しないが、通常入力の履歴内容の機密性は OS のファイル権限とディスク暗号化に依存する。
- **ログの長期監査**: 実行時のログ出力に本文を入れない実装と合成テストはあるが、収集されたログやクラッシュダンプに対する継続的な監査・自動検査はない。
