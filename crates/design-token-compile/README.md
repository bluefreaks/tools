# design-token-compile

Markdown の YAML フロントマターから色、余白、角丸、タイポグラフィを検証し、CSS やソースに変換します。入力パス、コントラスト方針、追加 JSON とそのスキーマ、Jinja テンプレート、出力先はプラン JSON で定義します。

```sh
design-token-compile --plan design-plan.json --output-dir generated
design-token-compile --plan design-plan.json --model
```

設定内の入力パスとテンプレートはカレントディレクトリから解決します。色は sRGB の 6 桁・8 桁の 16 進表記と `oklch(L C H)` に対応します。設定で実行コマンドを指定すると、生成したエンジンを実行し、プラットフォーム間で照合するベクトルを生成します。信頼できるプランとテンプレートを指定してください。

成功時の終了コードは 0、入力の不足や不正、検証または生成の失敗は 1、引数の誤りは 2 です。
