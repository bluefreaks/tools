# release-source

履歴に固定された Git ソースから、ファイルのサイズ、差分の行範囲、指定行の由来を取得します。容量を指定して調査対象を分割できます。

```sh
release-source inventory --repository . --revision "$commit" --recursive -- src
release-source patch --repository . --before "$base" --after "$commit" --context 12 -- src
release-source blame --repository . --revision "$commit" --line 3 --line 9 -- src/example.txt
printf '%s\n' '[{"id":"first","category":"text","group":"examples","bytes":12}]' |
  release-source batch --max-bytes 100 --max-per-category 4
```

- Git のリビジョンは省略なしの SHA-1 または SHA-256 です。パスはリポジトリのルートからの相対パスです。置換オブジェクトと不足オブジェクトの自動取得は無効です。Git の出力上限は 256 MiB です。
- `inventory` はパスとバイト数の配列を返します。通常ファイル以外のバイト数は `null` です。存在しないパスは配列に入りません。
- `patch` はパスごとに変更前後の行範囲を返します。各範囲は `start` と `count` を持ちます。ファイル名変更は削除と追加として記録します。`--edits` を指定すると追加行と削除行も返します。
- `blame` は指定した行番号とコミット ID の対応を返します。行番号は 1 から始まります。
- `batch` は入力配列の 0 始まりの添字を `batches` と `omitted` に分けます。通常はグループ名と ID 順に、同じグループをできる限りまとめます。`--limit` を指定すると入力順を優先して指定数まで詰めます。単独で容量を超える要素は入力エラーです。

成功時は標準出力に JSON を出し、終了コードは 0 です。Git の失敗や無効な入力は標準エラーに出し、非ゼロで終了します。`--help` で引数を確認できます。
