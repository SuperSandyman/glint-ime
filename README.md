# Glint IME

Linux の Fcitx5 または [Wayland 単体](#wayland-単体で使う)で使える日本語入力メソッドです。ローマ字を入力すると、未確定のかなが入力欄に表示され、変換候補が縦に並びます。変換は手元の CPU で実行します。

**v0.1.1 はソースコードでの配布です。** モデルなしでも、かな入力、ユーザー辞書、追加した辞書パックを試せます。文章のかな漢字変換には別途 [Mitsume のエンジンとモデル](docs/INSTALL.md#mitsume) を用意してください。

## 試す

確認環境は x86_64 Linux、Fcitx5 5.1.23、Qt 6 です。Nix が使える環境では、次のコマンドで動作を確認できます。

```sh
git clone --branch v0.1.1 https://github.com/SuperSandyman/glint-ime.git
cd glint-ime
./scripts/nix.sh develop .#fcitx5 -c ./scripts/check
./target/debug/glint romaji konnkaiha
./scripts/nix.sh develop .#fcitx5 -c ./scripts/check-fcitx5
```

最後のテストは一時プロファイルで Fcitx5 を起動します。普段の入力環境で使うには[インストール手順](docs/INSTALL.md)を参照してください。

## Wayland 単体で使う

Fcitx5 を介さずに起動する場合は、次の手順でビルドと隔離テストができます。

```sh
./scripts/nix.sh develop .#wayland -c bash -ec '
  cargo build -p glint-ffi
  cmake -S wayland -B target/wl -G Ninja
  cmake --build target/wl
  python3 wayland/test.py
'
```

コンポジターの入力メソッドに `target/wl/glint-wayland` を指定します。最初の seat で input-method-v2 と virtual-keyboard-v1 が揃えば v2 を使い、それ以外では input-method-v1 を使います。v1 の候補表示には input-panel-v1 が必要です。既存の入力メソッドとの同時起動は避けてください。

KDE Plasma で通常の端末から起動してもプロトコルが見えない場合は、`./scripts/nix.sh develop .#wayland -c cmake --install target/wl --prefix "$HOME/.local"` でインストールし、`~/.local/bin` がデスクトップの PATH にある状態で「仮想キーボード」から Glint IME を選びます。

Wayland の独自パネルは Noto Sans CJK JP を優先し、テーマが `auto` なら起動時に KDE のアクセント色を読み取ります。取得できないときは Breeze の青を使います。`GLINT_THEME_ACCENT='#4385ed'` でも指定できます。選択行に語義を表示するには、任意の `$XDG_CONFIG_HOME/glint-ime/meanings.tsv`（既定は `~/.config/glint-ime/meanings.tsv`）に「校正」と「誤りを直し整える」のように表記と説明をタブ区切りで1行ずつ保存してください。

ビルドには wayland-protocols の v1 XML と、[wlroots の protocol ディレクトリ](https://github.com/swaywm/wlroots/tree/0855cdacb2eeeff35849e2e9c4db0aa996d78d10/protocol) から同梱した input-method-v2、virtual-keyboard-v1 の XML を使います。

## 入力操作

| 操作 | 動作 |
| --- | --- |
| ローマ字を入力 | 入力中に最大3件の候補を表示（既定） |
| Tab または Space | 候補を選択 |
| ↑ / ↓ | 前後の候補に移動 |
| Enter | 選択中の候補、または未選択の読みを確定 |
| Backspace | 末尾のかなを1文字削除。例えば「きょ」は「き」に戻る |
| Esc | 元のローマ字に戻す。もう一度押すと入力を取り消す |

## 設定と制限

`glint-settings` から、候補数や表示までの時間、切替キー、テーマ、ハイライトの動き、ユーザー辞書を設定できます。選択履歴は既定でローカルに保存され、次回の候補順位に反映されます。設定で無効にできます。

- 入力欄内の未確定文字表示に対応しないアプリでは、Fcitx5 のパネルに表示します。
- 文字列の途中での編集はローマ字単位です。文節ごとの変換には未対応です。
- 候補のテーマを変更すると Fcitx5 Classic UI を使う他の入力メソッドにも反映されます。

[設定一覧](docs/CONFIG.md) · [安定性と検証手順](docs/STABILITY.md) · [Mozc に戻す](docs/MOZC-ROLLBACK.md) · [アンインストール](docs/UNINSTALL.md) · [不具合を報告](https://github.com/SuperSandyman/glint-ime/issues)

## ライセンス

Glint IME は [MIT License](LICENSE) で公開しています。[外部コンポーネントと配布範囲](docs/LICENSE-POLICY.md)もご覧ください。
