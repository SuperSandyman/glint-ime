# Glint IME のインストール

## ビルドと導入

Linux 向けのソース配布です。以下はリポジトリのルートで実行します。
同梱の Nix Flake は x86_64-linux 用です。Nix を使わない場合は Rust と Cargo、C++20 コンパイラ、CMake 3.20 以上、Fcitx5 5.1.23 以上の本体と開発ファイル、pkg-config、PangoCairo、wayland-client、wayland-protocols、wayland-scanner、Qt 6 Widgets と DBus の開発ファイルを用意し、各コマンドの `./scripts/nix.sh develop .#fcitx5 -c` を省略します。

```sh
# 一時ディレクトリで試す場合
./scripts/nix.sh develop .#fcitx5 -c ./scripts/install.sh --isolated-root artifacts/install-test

# ユーザー環境に導入する場合
./scripts/nix.sh develop .#fcitx5 -c ./scripts/install.sh --prefix "$HOME/.local"
```

インストーラーは既定の入力メソッドを変更しません。同じ場所に以前の Glint がある場合は上書きします。

1. `$HOME/.local/bin` を PATH に含めます。Fcitx5 がアドオンを見つけられない場合は、Fcitx5 を起動するセッションで `FCITX_ADDON_DIRS` に `$HOME/.local/lib/fcitx5` を追加します。既存の検索先は残してください。
2. 再ログインなどで Fcitx5 を起動し直し、設定の入力メソッド一覧から「Glint IME」を追加します。必要に応じて現在の言語だけを表示するフィルターを解除してください。
3. Glint IME に切り替えて `konnkaiha` と入力し、「こんかいは」が表示されることを確認します。設定画面は `glint-settings` で開けます。

## 隔離テストの診断

`./scripts/nix.sh develop .#fcitx5 -c ./scripts/check-fcitx5` は一時プロファイルで実行します。
Fcitx5 が異常終了した場合は、最後に表示される `target/fcitx5-failure.*` のログを確認してください。
`status 134` は異常終了（SIGABRT）、`status 124` は時間切れを示します。
不具合を報告するときは、端末の最後の2行に加えて、ログ内の最初のエラーとその前後も添えてください。

## Mitsume

文章の変換には以下の2点を別途用意します。Glint のビルドやインストールでは自動取得しません。

- [mitsume-engine](https://github.com/sizumita/mitsume-engine/tree/2eb502377e1b4fcb04fdd3fa20f801dca2b86772) の共有ライブラリ。エンジンのリポジトリでサブモジュールを初期化し、`cargo build --release -p mitsume-ggml --lib` でビルドします。出力は `target/release/libmitsume_ggml.so` です。
- [mitsume-v1-nano](https://huggingface.co/sizumita/mitsume-v1-nano/tree/439969321d08f1a198bb0ce77cb933d98b35bd3f) のモデル一式。重み、設定、語彙、辞書を同じディレクトリに置きます。

既定の配置先は `~/.local/share/glint-ime/lib/libmitsume_ggml.so` と `~/.local/share/glint-ime/models/mitsume-v1-nano/` です。`XDG_DATA_HOME` 設定時は `~/.local/share` をその値に置き換えます。

別の場所に置く場合は `~/.config/glint-ime/config.toml` の次の項目に絶対パスを指定します。既存の `[model]` セクションがある場合はその中を編集してください。

```toml
[model]
lib_path = "/path/to/libmitsume_ggml.so"
model_dir = "/path/to/mitsume-v1-nano"
```

CLI では次のように直接パスを指定できます。出力に `source=mitsume` があるとモデルによる変換に成功しています。

```sh
glint convert --raw kyou --lib /path/to/libmitsume_ggml.so \
  --model /path/to/mitsume-v1-nano --deadline-ms 3000
```

[設定の詳細](CONFIG.md) · [アンインストール](UNINSTALL.md)
