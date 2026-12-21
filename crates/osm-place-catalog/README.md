# osm-place-catalog

OpenStreetMap の PBF スナップショットから、駅、出入口、施設、目印の TSV を生成します。Osmium Tool で行政界のポリゴンを組み立て、地点が内側にある場合に所在地を補います。言語、選定基準、しきい値、確認済み地点は入力で指定します。

```sh
osm-place-catalog extract.osm.pbf places.tsv \
  --sha256 "$(shasum -a 256 extract.osm.pbf | cut -d ' ' -f 1)" \
  --policy policy.json --verified verified.tsv
```

実運用では、配布元を確認して記録した SHA-256 を指定してください。Osmium Tool 1.19.1 で動作を確認しています。PATH にある `osmium` を呼び出します。`--osmium` で実行ファイルを指定できます。履歴ではない、ノード、ウェイ、リレーションの順に整列したスナップショットを使用してください。

## 入出力

`--verified` は、ノード ID、種類、名称、出入口、所在地、案内、別名の順の、見出しなし UTF-8 TSV です。別名は `|` で区切ります。確認済み地点がなければ空のファイルを指定します。種類は `station`、`exit`、`named_exit`、`facility`、`park`、`shop`、`landmark` です。`exit` には駅との明示的な所属関係が必要です。`named_exit` はノードの名称と出入口を照合します。

出力は名称、出入口、所在地、案内、別名、緯度、経度の順の、見出しなし UTF-8 TSV です。入力データの配布条件を確認し、必要な出典とライセンスを添えてください。

成功時は終了コード 0、処理に失敗すると 1、引数が誤っていると 2 を返します。入力と全行を処理した後に出力ファイルを置き換えます。行政界の無効な形状や、同じ階層で所属名が複数ある地点では、その階層の名称を補いません。

## 選定基準の JSON

- `names`、`boundary_names`、`alias_keys`、`locality_keys` は優先順のタグキー配列です。`alias_limit` は各地点の初期別名数、`locality_joiner` は所在地ラベルの区切り、`text_delimiter_replacement` は名称にある縦棒の置換文字列です。
- `access` の `restricted` はアクセス制限を示す値、`lifecycle` は廃止や工事を示すタグキーの配列です。`closed` と `non_ground` は一致した地点を除外するタグと値の一覧です。
- `stations` には `railway_types`、`entrance_types`、`entrance_roles` の配列と、`localized_operator`、`localized_network` のタグキー、`operator_aliases` の名称対応表を指定します。`name_suffix`、`numeric_label_suffix`、`label_suffix` は名称や番号に付ける接尾辞です。`name_required`、`provisional_name`、`area_name`、`line_name`、`article_locality`、`explicit_name`、`number_name`、`number`、`number_suffix`、`alias_share`、`alias_share_exclusion` は Rust 正規表現です。`area_name` は駅名と路線名をこの順に取り出し、`article_locality` は `article_prefix` と駅名に続く所在地を取り出します。`surface_exclusions` は地上の駅候補から除外するタグと値の一覧です。
- `facilities` の `shops`、`parks`、`facilities` は収録するタグと値の一覧です。`standalone_name`、`restricted_facility`、`restricted_entrance`、`named_entrance`、`verified_exit_suffix` は Rust 正規表現です。`main_entrance_label` は名前のない正面入口の表示名です。
- `landmarks` の `ignored_names`、`monument_types`、`statue_types` は値の配列です。`excluded_features` は除外するタグと値の一覧です。`viewpoint_name`、`statue_name`、`meeting_artwork_name` は Rust 正規表現です。
- `boundaries` は広域から狭域の順の階層です。各要素に `level` の文字列と `name` の正規表現を指定します。コードで絞る場合は `code_key` と `code` の正規表現を指定します。
- `selection` に重複候補をまとめる `station_duplicate_metres`、`other_duplicate_metres` と、入口があれば施設本体を省く `station_entrance_metres`、`other_entrance_metres` をメートルで指定します。

タグと値の一覧は `{"amenity":["library","theatre"]}` の形式です。どれかのタグの値が一致したときに条件を満たします。

[Osmium Tool のマニュアル](https://docs.osmcode.org/osmium/latest/) · [Rust 正規表現](https://docs.rs/regex/latest/regex/#syntax)
