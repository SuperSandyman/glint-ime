# ライセンスと配布範囲

Glint IME のソースコード、ドキュメント、テーマは MIT License で公開しています。
著作権表示とライセンス本文はリポジトリ直下の `LICENSE` にあります。
辞書テスト用の合成データについては `tests/fixtures/dict/README.md` に記載の CC0-1.0 が適用されます。

本リリースの配布物はソースコードです。Rust の依存関係は `Cargo.lock` で固定し、ビルド時に Cargo が解決します。Fcitx5 と Qt 6 は利用環境のライブラリを使用します。

## 参考にした設計原則

[Meltype](https://github.com/meltype/Meltype)（GPL-3.0-or-later）と [Mozkey](https://github.com/koyasi777/mozkey)（Mozc 由来の BSD-3-Clause 等）の公開文書から設計原則を独立に整理し、[docs/STABILITY.md](STABILITY.md) に帰属とともに記載しています。両プロジェクトのコードや文面はコピーしておらず、GPL-3.0-or-later のコードは本リポジトリに持ち込んでいません。

## オプションの変換エンジン

- [mitsume-engine](https://github.com/sizumita/mitsume-engine)（Apache-2.0）を共有ライブラリとしてロードします。ggml やエンジン付属データのライセンスと通知は上流の配布物を参照してください。
- [mitsume-v1-nano](https://huggingface.co/sizumita/mitsume-v1-nano)（Apache-2.0）はローカルに配置したモデルを使用します。

これらのライブラリとモデル、Mozc の辞書、外部学習データ、ユーザー辞書や入力履歴は配布物に含めていません。外部コンポーネントにはそれぞれのライセンスが適用されます。
