# android-manifest-check

Android Gradle Plugin が出力したマージ済みの AndroidManifest.xml を、呼び出し元が指定する JSON ポリシーで検証します。

```sh
android-manifest-check merged/AndroidManifest.xml --policy policy.json
```

ポリシー例です。値は呼び出し元で実際のリリース方針に合わせて設定します。

```json
{
  "package": "example.app",
  "allowed_permissions": ["android.permission.INTERNET"],
  "forbidden_permissions": ["android.permission.CAMERA"],
  "allow_sdk_23_permissions": false,
  "application_attributes": {"allowBackup": "false"},
  "application_metadata": {"collect_diagnostics": "false"},
  "allow_foreground_service_types": false,
  "allowed_exported_components": {"activity": ["example.app.Launcher"]},
  "required_components": [
    {
      "kind": "service",
      "name": "example.app.Discovery",
      "attributes": {"exported": "false"},
      "required_metadata": ["example.app.registrar"],
      "forbidden_metadata_name_substrings": ["debug"]
    }
  ]
}
```

`allowed_exported_components` に省略した要素種別の許可リストは空です。
エクスポート検査はマージ済み XML の明示的な `android:exported="true"` を対象とします。
API レベル別の権限を許可した場合も、権限名は許可リストを通過する必要があります。
必須コンポーネントでは、要素の属性、直接のメタデータ名、および大文字小文字を区別しない名前の禁止部分文字列を指定できます。
入力は UTF-8 のマージ済み XML と JSON です。Android のリソース参照は XML に記録された文字列として比較します。

終了コードは成功時に 0、ポリシー違反や読み込み・解析失敗時に 1、引数の不備で 2 です。
