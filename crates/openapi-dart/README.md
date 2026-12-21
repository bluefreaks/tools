# openapi-dart

解決済みの OpenAPI 3.1 JSON から、Dart の REST クライアント、モデル、問題コードを生成します。生成するコードは Dio と呼び出し側が指定する Dart の通信・入出力ライブラリを使います。

## 使い方

```sh
openapi-dart schema-path --contract contract.json
openapi-dart client --contract contract.json --config dart.json --output lib < expanded.json
openapi-dart problems --contract contract.json --central-codes codes.json \
  --source-dir lib --exception-import package:example/failure.dart \
  --exception-type AppException < expanded.json > problem_code.dart
dart format lib problem_code.dart
```

OpenAPI の参照オブジェクトは事前に解決します。コンポーネントスキーマの参照は入力に残します。`schema-path` は `schemaPath` をマニフェストの場所から解決して表示します。`client` と `problems` は標準入力を読みます。

`contract.json` に `schemaPath`、`excludeTags`、`toleratesUnknownEnumValues: false`、`validatesResponseConstraints: true`、`enforcesDeclaredSuccessStatuses: true` を指定します。`dart.json` の最小構成は次のとおりです。

```json
{
  "clientDirectory": "api",
  "modelDirectory": "models",
  "rootFile": "service.dart",
  "rootClass": "Service",
  "clientImport": "transport/client.dart",
  "wireImport": "package:example/wire.dart"
}
```

`lowerEnums` はスキーマ名から `importUri`、任意の `domainType`、任意の `memberOverrides` への対応表です。`preload` には読み込む `schema` と `tag` を指定できます。既存クライアントとの互換性を保つ場合は `optionalFields` に `field` と `whenSibling` の組、`reportedFields` にフィールド名と参照先スキーマ名の対応を指定します。`timeoutExtension` は既定で `x-timeout-ms` です。`operationExtensions` に呼び出し側の検証済み拡張名を指定できます。

## 対応範囲

- `client` はタグが一つの GET、HEAD、POST、PUT、DELETE を扱います。JSON、バイナリ、空の応答、条件付き GET に対応します。モデルはオブジェクト、配列、スカラー、列挙型、判別子付き `oneOf`、nullable 型を扱います。
- `client` は指定先の生成ファイルを更新します。生成済みの印があり、今回の出力に含まれない Dart ファイルをクライアントとモデルのディレクトリから削除します。
- `problems` は `ProblemCode` と判別子付き問題応答から、定数と操作別の列挙型を生成します。`codes.json` に共通処理するコードを文字列配列で指定します。指定ディレクトリ内の Dart ソースを走査し、操作を呼び出すコードに対応する列挙型の参照があることを確認します。

成功時は終了コード 0 です。入力や生成先の異常は 1、コマンドライン引数の誤りは 2 です。
