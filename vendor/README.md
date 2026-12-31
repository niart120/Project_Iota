# 同梱する依存

`moq-video` は [crates.io の 0.22.11](https://crates.io/crates/moq-video/0.22.11) を展開し、ルートの `[patch.crates-io]` から参照する。原本の .crate の SHA-256 は `7192cb099bccfc040da6d3cff690bf0fddce79c7a2d3f581ca14c8727fd4dc8f`。配布には [上流の MIT ライセンス](https://github.com/moq-dev/moq/blob/ce11c2e22a42e97e0fe05038c887615673b7225f/LICENSE-MIT) を使う。

## Windows のエンコーダー選択

[Media Foundation バックエンド](moq-video/src/encode/backend/mediafoundation.rs) は、OS の列挙順とアダプター指定を維持し、起動・コーデック設定・出力形式設定に成功した最初の候補を使う。低遅延モードを要求し、B ピクチャー数の指定に対応する候補では 0 を設定する。失敗した候補は終了してから次を試す。全候補の失敗時は名前と理由を返す。入力形式の設定は初回フレームで行い、この時点以降のエラーでは再選択しない。

更新時は配布元の .crate と比較し、上記ファイルと [テスト用の起動処理](moq-video/src/encode/backend/mediafoundation/tests.rs) の差分を確認する。上流が同じ条件で候補を再試行できる場合はパッチの要否を見直す。

Windows では `cargo test --locked hardware_encoder_with_cpu_i420 -- --ignored --nocapture --test-threads=1` で H.264 と H.265 を検証する。先頭候補が出力設定を拒否する複数 GPU 機では、後続のエンコーダーで合成 I420 を圧縮し、解放後に再度起動できることを確認する。

## 配布時の表示

`xtask/src/notices.rs` は配布元が同じ MoQ 関連クレートのうち、ライセンス本文のない確認済みの版にも同梱の MIT 本文を使う。`licenses/ebml-iterable-MIT.txt` は [ebml-iterable の LICENSE](https://github.com/austinleroy/ebml-iterable/blob/main/LICENSE) に由来する。依存更新時は配布元と本文を再照合する。
