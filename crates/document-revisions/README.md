# document-revisions

Git で管理する複数言語の Markdown 文書で、公開済みの版を照合し、改訂履歴を記録します。文書の場所、言語、変更区分、予告期間、同意の更新条件、出力先は呼び出し側の JSON 設定で指定します。

```sh
document-revisions --policy revisions-policy.json generate
document-revisions --policy revisions-policy.json check --base HEAD
document-revisions --policy revisions-policy.json bump --base HEAD --change sample=minor
```

カレントディレクトリを対象 Git リポジトリのルートにします。`generate` は既定の出力先へ TypeScript を書き出します。`bump` は Markdown、JSON の履歴、TypeScript を更新します。予告を要する区分には `--notice-on` と `--effective` を ISO 日付で渡します。Markdown の先頭に二重引用符で囲んだ `version`（`YYYY.M.N`）と `effectiveDate`（`YYYY-MM-DD`）が必要です。同じ設定の実行は指定したロックファイルで直列化されます。

成功時は終了コード 0、設定、履歴、Git 基準、入出力の不備は 1、CLI 引数の誤りは 2 です。
