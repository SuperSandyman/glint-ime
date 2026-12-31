# Glint IME v0.1 アンインストール手順

Glint はインストール時に対象プレフィックス以外（既定 IME・既定辞書・
`~/.config/fcitx5`・既存プロセス）を変更しません。そのため、アンインストールは
`scripts/install.sh` が配置したファイルと、必要なら隔離データのみを削除します。

## 1. 配置物のみ削除

```sh
# --isolated-root で入れた場合
./scripts/uninstall.sh --isolated-root artifacts/install-test

# --prefix で入れた場合
./scripts/uninstall.sh --prefix /path/to/prefix
```

削除対象（プレフィックス配下のみ）:

- `bin/glint`
- `bin/glint-settings` と `share/applications/glint-settings.desktop`
- `lib/fcitx5/glint-ime.so`
- `lib/fcitx5/libglint_ffi.so`
- `share/fcitx5/addon/glint-ime.conf`
- `share/fcitx5/inputmethod/glint-ime.conf`
- `share/glint-ime/`（config example, install manifest）
- `share/doc/glint-ime/`

`--isolated-root` の場合は、生成した隔離 `env.sh` も削除します（隔離 HOME や
XDG プロファイルは `--purge-data` を指定しない限り残します）。

## 2. 履歴・モデル等のユーザーデータ削除（明示時のみ）

```sh
# データディレクトリを明示する（安全のため XDG_DATA_HOME 未設定時は
# 実ホームを削除せずエラーにします）
XDG_DATA_HOME=/path/to/xdg-data ./scripts/uninstall.sh --prefix /path/to/prefix --purge-data

# 隔離 root のデータも同時に削除
./scripts/uninstall.sh --isolated-root artifacts/install-test --purge-data
```

削除されるデータ: `<data>/glint-ime/`（`history/history.jsonl`, `models/`, `lib/`,
`themes/`, `dict/` 等、将来配置したものも含む）。設定
`<config>/glint-ime/config.toml` と既定 IME のプロファイルは削除しません。
不要なら手動で削除してください。

## 3. 実環境へ入れた場合の注意

- Fcitx5 の既定 IME を Glint に切り替えた場合は、`docs/MOZC-ROLLBACK.md` の
  手順で Mozc 等へ戻してから Fcitx5 を再起動してください。
- 実行中の Fcitx5 プロセスは停止しません。設定変更を反映する場合のみ、
  利用者が自身の Fcitx5 を再起動してください。
