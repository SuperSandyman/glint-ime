# Glint IME の設定

アプリメニューの「Glint IME 設定」、Fcitx5 の Glint IME 設定ボタン、または
`glint-settings` から開きます。「保存」で反映し、「キャンセル」で破棄します。
Glint は次の入力時に変更を検出します（確認間隔は 500 ms）。

- **入力と変換** で切替キー、履歴、変換候補数、文脈の長さ、タイムアウトを設定できます。
  `conversion.preview_count` は入力中の候補数（既定 3、0 で無効、最大 8）、
  `conversion.preview_delay_ms` は待ち時間（既定 50 ms、10〜500 ms）です。
- **外観と動き** では変換時のハイライトを設定できます。
  `theme.glow_enabled`、`glow_duration_ms`（120〜180）、`glow_intensity`（0〜0.35）、
  `reduce_motion` に対応します。システムの動きの抑制や環境変数の指定が優先されます。
  候補の配色は Fcitx5 Classic UI の共通設定です。明示的にテーマを選んで保存すると
  Mozc などにも適用され、明暗の自動切替がオフになります。元に戻すには以前のテーマを選び、
  必要なら Fcitx5 の Classic UI 設定で明暗の自動切替を有効にします。
- **ユーザー辞書** で行を追加し、読みと単語を入力します。既存のセルはダブルクリックで編集できます。
  読み全体が一致した登録語がモデルの候補より先に表示されます。ファイルは
  `$XDG_DATA_HOME/glint-ime/dict/user.tsv`（既定は `~/.local/share/glint-ime/dict/user.tsv`）です。
  同梱の `glint-dict state -` で有効なパックを確認できます。
  `glint-dict enable - PACK_ID VERSION` で導入済みパックを有効にすると、
  読み込みと検証が終わったパックから候補に加わります。

## 1. 設定ファイルの場所

- 既定: `$XDG_CONFIG_HOME/glint-ime/config.toml`
  (`XDG_CONFIG_HOME` 未設定時は `$HOME/.config/glint-ime/config.toml`)
- 明示指定:
  - CLI: `--config` は `ffi-selftest` のみ。通常 CLI は引数で上書き可能。
  - FFI: `glint_session_new(path)` / `glint_session_reload_config(path)`。
    `NULL`/空文字は既定パス。
  - Fcitx5 アドオン: 環境変数 `GLINT_IME_CONFIG` があればそのパス。
- ファイルが存在しない場合は既定設定で動作します。
- 構文エラー時: `glint_session_new` は NULL、`glint_session_reload_config` は
  `GLINT_ERR_CONFIG` を返し、以前の設定を維持します。
- 未知キーは警告として無視、数値範囲外はクランプされます
  (`Config::parse` / `Config::warnings`)。

例: `config/glint-ime.config.example.toml` を参照。

## 2. セクションとキー

### `[keys]`

| キー | 既定 | 説明 |
|---|---|---|
| `layout` | `"us"` | 対応配列。US 配列のみ正式サポート（JIS 固有キー必須ではない） |
| `switch_keys` | `["Shift+Space", "Ctrl+Space"]` | 切替キーの配列。`Shift`/`Ctrl`/`Alt`/`Super` + キー名（`space`, `enter`, `tab` 等）または 1 文字 |

切替キーの動作:
- `Off`/`Direct` から押すと `Composing` へ。
- 未確定 preedit がある間は吸収され、preedit を失わない。
- 未確定 preedit が無い `Composing` から押すと `Direct` へ。
- 保護入力中はアドオンが消費せず、クライアントへそのまま透過。

### `[conversion]`

| キー | 既定 | 範囲/備考 |
|---|---|---|
| `deadline_ms` | `250` | 10–10000。期限切れ結果は破棄し、かな/原文フォールバックを提示 |
| `max_candidates` | `8` | 1–16 にクランプ |
| `context_chars` | `40` | 左文脈としてモデルへ渡す最大文字数 |

### `[model]`

| キー | 既定 | 説明 |
|---|---|---|
| `id` | `"mitsume-v1-nano"` | モデル識別子 |
| `lib_path` | `""` | `libmitsume_ggml.so` のパス。空なら `GLINT_MITSUME_LIB` → `$XDG_DATA_HOME/glint-ime/lib/libmitsume_ggml.so` |
| `model_dir` | `""` | モデルディレクトリ。空なら `GLINT_MITSUME_MODEL` → `$XDG_DATA_HOME/glint-ime/models/mitsume-v1-nano` |
| `threads` | `2` | 1–32 |
| `lm_quant` | `3` | 0–6 (`3`=F16) |

モデルは CPU のみ (`device_mode=1`)。共有ライブラリはワーカースレッド上で
初回変換時に遅延ロードされ、UI イベントループをブロックしません。
ライブラリ/モデルが無い、ロード失敗、変換エラー、期限超過の場合は
Core が辞書候補＋かな＋原文（literal）フォールバックを提示します。
全文一致がない場合、先頭の4〜19文字の語と助詞の組み合わせを最大2か所調べ、辞書の表記に残りの読みをつなげた候補も提示します。
モデル設定を変更して `glint_session_reload_config` するとアダプタが差し替わります。

### `[typo]`

| キー | 既定 | 説明 |
|---|---|---|
| `auto` | `0.905` | 高信頼 (PreferTopCandidate) 閾値。**自動確定はしない** |
| `show` | `0.40` | 中信頼 (PresentSuggestions) 閾値。低信頼は原文維持 |

データディレクトリ（既定は `~/.local/share/glint-ime`）の `typo/` に
`dictionary-40k-ja.json` と `model-b-lightgbm.txt` を配置し、Fcitx5 を再起動します。
母音を含む小文字の英字3〜32文字のローマ字から補正候補を計算し、閾値を満たす最上位の読みを変換します。
ファイルがない場合やモデル検証に失敗した場合は補正を無効にします。

### `[history]`

| キー | 既定 | 説明 |
|---|---|---|
| `enabled` | `true` | `false` で記録・参照を停止（学習 OFF） |
| `max_entries` | `1000` | 1–100000。超過分は学習スコアに基づいて削除 |

- 保存先: `$XDG_DATA_HOME/glint-ime/history/history.jsonl`（ローカル限定）。
- 明示的に確定した変換候補を非同期で記録し、同じ読みの候補を頻度と新しさで並べ替えます。ユーザー辞書の登録語が最優先です。
- 誤タイプ補正の選択は補正後の読みを使い、通常の履歴とは別のキーで記録・参照します。
- 保護入力 (`glint_session_set_protected` / パスワード欄) では記録も読み出しも行いません。
- 一時ファイル + `fsync` + `rename` の原子的保存。
- 破損ファイルは `history.jsonl.corrupt*` へ退避して安全に空から再初期化します。

### `[theme]`

| キー | 既定 | 説明 |
|---|---|---|
| `id` | `"auto"` | `auto` で `GLINT_THEME_BASE` / `KDE_COLOR_SCHEME` / `COLORSCHEME` / `GTK_THEME` の dark 判定、不能時 `breeze-light`。明示 id は検証後そのまま |

Wayland の input-method-v1 で zwp_input_panel_v1 とインライン入力が利用できる場合、Glint が候補を描画し、コンポジターが配置します。
独自パネルではキーボードで候補を選択します。クリックやタップは背後のアプリに届きます。
選択時の光は設定した時間で滑らかに弱まります。input-method-v2、X11、クライアント側で候補を表示する環境などでは
Fcitx5 の標準表示を使い、アニメーションは行いません。FFI の
`glint_theme_resolve` / `glint_theme_export_fcitx5` が決定的な `theme.conf` を
書き出します。テーマは入力状態・候補順位・キー処理を変更しません。

## 3. 環境変数

| 変数 | 用途 |
|---|---|
| `XDG_CONFIG_HOME` | 設定の既定ルート（`glint-ime/config.toml`） |
| `XDG_DATA_HOME` | モデル/履歴/データの既定ルート（`glint-ime/`） |
| `GLINT_IME_CONFIG` | Fcitx5 アドオンが `glint_session_new` に渡す設定パス |
| `GLINT_MITSUME_LIB` | `libmitsume_ggml.so` の明示パス（設定 `lib_path` が空のとき） |
| `GLINT_MITSUME_MODEL` | モデルディレクトリの明示パス（設定 `model_dir` が空のとき） |
| `GLINT_THEME_BASE` | `theme.id="auto"` の light/dark 判定ヒント |
| `GLINT_MITSUME_ASSET_ROOT` | テストスクリプトが参照するインポート済み資産ルート |

## 4. 保護入力・直接入力・切替

- モード: `Off` / `Direct` / `Composing` / `Converting`、分類は保護入力を加えた
  `Off` / `Direct` / `Composing` / `Converting` / `Protected`。
- Fcitx5 アドオンは `CapabilityFlag::PasswordOrSensitive` を検出すると
  `glint_session_set_protected(1)` を呼び、以後のキーを消費せず透過します
  （preedit/候補はクリア、履歴は停止）。
- `Off`/`Direct` では通常キーを消費せず透過します（英数字・URL・コード保護）。
- ローマ字として解釈できない入力（`https://...`、`qwerty`、記号混在など）は
  変換バックエンドへ送らず原文 literal を保持します。
- 未確定の子音（例 `kak` → preedit `かk`、`pending_suffix=k`）や表記揺れ
  (`shi`/`si`, `tsu`/`tu`, `fu`/`hu`) は Composer が原文と共に保持します。

### 「ん」の入力

`nn` または `n'` で「ん」が確定します。母音やヤ行が続いても読みは変わりません。

| 打鍵 | 読み |
|---|---|
| `suironnennjinn` | すいろんえんじん |
| `shinnyou` | しんよう |
| `konnnichiha` または `kon'nichiha` | こんにちは |

`konnichiha` は「こんいちは」と表示され、従来の「こんにちは」も変換候補に入ります。

## 5. 取消・未確定保持

- `Escape`（Converting または Composing）: 変換を破棄し、**元の打鍵原文**
  （例 `kyou`）を preedit に復元します。候補はクリアされます。
- もう一度 `Escape`: preedit をクリアします。
- フォーカス移動/IM 切替時の `reset`: 未確定 preedit は失わず、フォーカスが
  ある通常入力では確定文字列としてコミットします（保護入力時はクリアのみ）。
- 修正入力（文字追加・Backspace）は世代を進め、古い変換結果を破棄します。

安定性の不変条件、テストとの対応、未検証の範囲は [STABILITY.md](STABILITY.md) を参照してください。
