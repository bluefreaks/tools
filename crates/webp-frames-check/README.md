# webp-frames-check

WebP の静止画、または指定した最小フレーム数を満たすアニメーションを検査します。

```sh
webp-frames-check --still still.webp
webp-frames-check --min-animation-frames 2 animation.webp
webp-frames-check --still - < still.webp
```

入力はファイルまたは標準入力です。入力は最大 32 MiB、各フレームの展開先は最大 64 MiB です。静止画の画素データまたは全アニメーションフレームをデコードします。

成功時は出力なしで終了コード 0、入力・検査の失敗は 1、引数の誤りは 2 です。
