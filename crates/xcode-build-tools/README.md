# xcode-build-tools

Xcode のビルド設定や成果物を、ローカルで用意した入力で検証します。引数の詳細は `xcode-build-tools <command> --help` で確認できます。

- `deployment-target` は JSON のバージョンと xcconfig の継承を検証し、指定した出力を原子的に更新します。
- `select-destination` は `xcrun` で実機と起動済みシミュレータを列挙し、選んだ種類・識別子・名前を `|` 区切りで出力します。実機を優先し、候補が複数ならエラーになります。
- `select-simulator-slot` は標準入力の `simctl list --json` を読み、既存の識別子・デバイスタイプ・ランタイム・余分な識別子の順に `|` 区切りで出力します。シミュレータの作成と削除は呼び出し側が行います。
- `latest-test-run` は指定されたディレクトリから更新日時が最新のシミュレータ用テスト構成を選びます。
- `with-timeout --seconds 30 -- command` は子プロセスの終了コードを返します。期限を超えると終了させて `124` を返します。
- `sqlite-package-checksum` は Dart のロックファイルからパッケージの SHA-256 を出力します。`prefetch-sqlite` は `curl` でアセットを取得し、固定されたパッケージのハッシュを照合してキャッシュします。
- `resolve-signing-profiles` は、呼び出し側が渡した ASC の一覧と要求権限を使って `asc` でプロファイルを検証し、欠けているものを作成します。プロファイルのディレクトリは呼び出しごとに用意します。
- `verify-bundle` は署名されたアプリと拡張機能を JSON ポリシーに従って検証します。署名情報とネイティブシンボルの読み取りには macOS の `codesign`、`xcrun`、`otool`、`strings`、`file` を使います。
- `verify-firebase-archive` はアーカイブの Info.plist にあるバンドル、バージョン、Google ログインの設定値を検証します。

成功時は `0`、入力または処理のエラーは非ゼロで終了します。プロファイルの作成には、呼び出し側で設定した App Store Connect の認証と権限が必要です。
