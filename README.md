# Glint IME

Linux の Fcitx5 で使える日本語入力メソッドです。ローマ字を入力すると、未確定のかなが入力欄に表示され、変換候補が縦に並びます。変換は手元の CPU で実行します。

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

## 入力操作

| 操作 | 動作 |
| --- | --- |
| ローマ字を入力 | 入力中に最大3件の候補を表示（既定） |
| Tab または Space | 候補を選択。選択中は現在位置と総数を表示 |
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
