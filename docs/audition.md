# 試聴してから取り込む（AI-040）

アプリ内の MCP で開いている曲を使う。単独起動の MCP の作業コピーは別のセッションに渡らない。操作の引数は `ops_schema` で確認できる。以下の表は `run_read` と `run_edit` に渡すコマンド名と引数の例。ID と版は実際の返答から取る。

| 操作 | 引数 |
|---|---|
| `ai.request.begin` | `{"title":"伴奏の長さ","draft":true}` |
| `note.query` | `{"tracks":["trk_2","trk_3"],"range":"33.1.0..35.1.0","pitch-min":60}` |
| `note.apply` | `{"tracks":["trk_2","trk_3"],"range":"33.1.0..35.1.0","pitch-min":60,"revision":"取得した版","length-by":-96}` |
| `mix.listen` | `{"range":"33.1.0..35.1.0","compare":true,"revision":"変更後の版","audio":true,"svg":true,"expect":true}` |
| `ai.request.end` | `{}` |

1. 区間は開始を含み終了を含まない。`overlap:true` で前から伸びる音も含める。音高と長さの上下限は両端を含む。除外は最初に外れた条件ごとの件数で、`details:true` で個々の理由も返す。`compact:true` なら読取は対象 ID 一覧、編集は集計だけになる。通常の編集結果で `changes` の前後と区間をまたぐ音を確認する。
2. `revision` は曲の内容から計算する。`note.apply` の後は `result_revision` を使う。もう一度調整する場合は依頼の終了前に再度選択、編集、比較する。`ai.request.status` の `comparison` で原曲・案・比較済みの版と競合を確認できる。原曲の版は比較の `base` に指定できる。
3. 比較は原曲、案の順。既定は全体で、`tracks` で最大32トラックを個別に測れる。人はコマンドパレットで `mix.preview.base` と `mix.preview.draft` を切り替え、`mix.preview.stop` で止める。直近の比較の先頭の対象を15分間再生できる。`ai.request.accept` は一手で取り込み、`ai.request.revert` は破棄する。いずれも人専用。取り込み後は通常のピアノロールで直して保存する。比較後に案を編集したら再比較する。原曲の変更と競合したら破棄して作り直す。
4. 大きい結果の `summary` と `data` に版、対象数、除外理由別件数がある。全体が必要なら同じ接続の `ops.get-result` に `{"id":"結果ID","page":0,"page-chars":4194304}` を渡す。返った `pages` に従って同じ文字数で順に `text` を連結し、JSON として読む。既定は4096文字。権限が必要で、15分経過時または容量超過でページを取得できなくなる。音声は `wav_base64` のステレオ浮動小数点 WAV、図は `svg`。長い場合は区間を分ける。
5. 切断後は `ai.request.status` の未保存状態と版を確認し、同じサーバーで `ops.receipt` を照会する。結果が不明な編集は自動再送しない。外部ファイルや音源の変更は曲の版で検出できないため再比較する。

## 外部音源

`plugin.capabilities` で設定と内部譜面の対応を確認する。`mix.listen` の `rendered`、`readiness`、`signal` は別の情報。準備を確認できない場合は unknown。録音素材と元譜面の同期は推測しない。`expect:true` は無音時に警告する。休符では省く。準備に時間を要する VST3 は起動前に環境変数 `XIRIUS_VST3_WAIT=plg_7=15` のようにインスタンスと秒数（1〜120）を指定できる。`XIRIUS_VST3_PACE=1` はその音源を使うレンダーを実時間に合わせる。拡張試聴の `timeout` は秒単位。別プロセスから `job.list` と `job.cancel` を使える。停止は準備待ちや処理ブロックの境界で確認し、音源内部で停止中の呼び出しを強制終了しない。

対応する Synthesizer V Studio 2 VST3 の単一トラックの主グループは `plugin.score.list` に `id` を指定して取得する。四分音符は 705600000 単位。例として `plugin.score.set` に次を渡す。

```json
{"id":"plg_7","revision":"取得した版","follow":true,"notes":[{"index":0,"duration":705600000,"lyrics":"あ"},{"index":1,"onset":705600000,"pitch":62}]}
```

番号は0始まり。最終形で重なりや順序の逆転を拒否する。歌詞変更時はその音の発音指定を消す。曲線の時刻は既定で保持し、`follow:true` で音の区間内を比例変換する。隣接音の境界は後の音に属する。時刻が逆転する場合は拒否する。保存と再読込で譜面を照合し、発音は別途試聴する。

## 外部音源の公開設定

`plugin.capabilities` の params と外部の `plugin.param.list` は設定済みの値です。
`mix.listen` に `{"range":"1.1.0..1.2.0","param-search":"cutoff"}` を渡すと、
試聴で開いた音源が公開する名前の部分一致で parameters を返します。
plugin と param（番号の文字列）で識別します。空の配列は該当なし、または情報を取得できない場合です。
unit は表示単位で、取得できなければ null。value_range は設定時の範囲で、VST3 は単位にかかわらず正規化した 0〜1 です。
ほかの形式で範囲を取得できないときは null です。名前が得られても書き込みや発音は保証されません。

`also` は内蔵専用です。外部では次のように `ai_batch` を使い、id と param は試聴結果の値に置き換えます。

```json
{"title":"音色を調整","commands":[
  {"command":"plugin.param.set","args":{"id":"plg_1","param":"1","value":0.2}},
  {"command":"plugin.param.set","args":{"id":"plg_1","param":"2","value":0.6}}
]}
```

VST3 で一つでも範囲外なら全件取り消します。成功後に同じ区間で再試聴してください。
