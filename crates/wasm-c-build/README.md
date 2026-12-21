# wasm-c-build

Zig で C ソースを import のない WebAssembly モジュールにコンパイルします。

`wasm-c-build --manifest input.json --output build/module.wasm`

JSON には HTTPS URL `archive_url`、SHA-256 `archive_sha256`、展開先の相対パス `archive_root`、要求する `zig_version`、64 KiB の倍数の `max_memory_bytes`、C ソースの配列 `local_sources` と `archive_sources`、公開シンボルの配列 `exports` を指定します。`local_sources` はマニフェストからの相対パスを使用できます。`archive_sources` はアーカイブのルートからの相対パスです。ローカルのヘッダーなどは `local_inputs` に指定するとキャッシュの判定に含まれます。

`zig`、`curl`、`tar` を PATH から呼び出します。入力と生成物が隣接する `.sha256` と一致すればビルドを省略します。成功は 0、検証・ダウンロード・コンパイル・書き込みの失敗は 1、引数エラーは 2。
