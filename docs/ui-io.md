# UI の I/O と完了の境界（PRJ-031）

通常の GPUI 窓は `Studio::bind_window_io` で worker を使う。CLI、オフラインの Session、
撮影・計測用の同期アダプターとは入口を分ける。起動時の encoder・インストール先・OS の
motion 設定は、GPUI executor と窓を作る前に worker で取得する。起動前の join は、この
bootstrap だけに限る。窓を作った後は完了を poll する。

## 操作と所有者

| 操作 | I/O・待ちを実行する場所 | UI が扱う物 |
|---|---|---|
| 接続 MCP の Session コマンド全体 | 実 Session の worker。open/save は専用の所有者プロトコルを先に使う | 受付と完了。名前の分類から漏れた拡張も UI では実行しない |
| 場所・お気に入り・非表示の Session コマンド | Session worker。先に受付済みの Browser 保存を待ち、同じファイルの read/modify/write を直列化する | Browser の差分保存を維持する。待つのは worker だけ |
| パレットの問い合わせ | 同じ Session worker | 以前と同じ結果フォーム。メニューの Session dry-run は引数の検査だけでディスクを読まない |
| UI マクロ | `run_parsed` と `run_command` から同じ継続へ入り、tick/idle が所有者の完了後に次へ進む | 表示用 Session は編集・保存・履歴移動を拒否する。最後と失敗・中止時の group 終端は実 Session に対して行う |
| UI の異常時ログ | application FIFO の `log`。stderr の file/pipe も worker | メッセージの受付。終了時は受付済み出力の完了を確認する |
| パネル寸法の読込・保存 | `ancillary_io` の FIFO | snapshot と完了。読込中の drag・reset は古い snapshot より優先する |
| 版の一覧・詳細 | 同じ FIFO。保存先・lane・モデルごとのキャッシュ | 一覧、現在選んだ版の詳細。保存途中の自動版は Session のメモリーから補う |
| cleanup のメニュー・確認一覧 | FIFO の `read_view` | 曲と素材参照所有者が一致する一覧。実行時にも worker が使用中の素材を確認する |
| グルーヴ MIDI の取り込み | FIFO の `read_groove` | 曲の所有者が一致した結果だけ適用する |
| 初回編集時の下書き | 次の idle・drag 終了後に `Saving` の Session worker | 同じ callback 内の後続編集と押している音を保持する。下書きは保存済みとは扱わない |
| 保存後に不要になった下書き | application FIFO | 削除要求の受付。通常の曲を下書きとして削除しない |
| 空のまま離れた曲の下書き | 同じ FIFO（保存後の削除と同じ入口） | 削除要求の受付。曲が実際に替わる・窓を閉じる時に出す。`drafts` の下だけを消し、消せなくても離れる操作は止めない（失敗は記録だけ） |
| history・version・file・cleanup の実行 | `io_command` から既存の Session worker | 完了後の選択復元、一覧更新、MCP の返答 |
| About・更新確認・クラッシュ記録・license | application FIFO。ダウンロードは既存の worker | 既存の画面に完成した値だけ反映する。検証が済むまで終了・インストールを予約しない |
| ファイル・URL を OS で開く | application FIFO または `os` の desktop worker | 受付。OS プロセスの生成失敗は worker が記録する |
| cleanup の繰り越し・終了通知 | application FIFO | 繰り越し一覧は UI の受領後に該当行だけ acknowledgement する |
| 閉じると決まった時の更新の installer（UI-282） | application FIFO の `hold_with`・`launch_installer` | installer の再検証と保持が済むまで閉じず、その間の入力を止める。起動は保持したその file だけ。起動できなければ印を書く。窓の無い時だけその場で行う |
| 最後の窓の終了処理 | application FIFO | executor は停止せず、installer 再検証・起動、cleanup の待ち・通知書込の完了を確認する |
| MCP の起動 | `start_window` の所有者 worker | readiness の完了だけ受け取り、サーバーを Screen に保持する |
| OS の motion 設定の再取得 | `MotionWatch` の worker | 前回の値と完了 |
| 外部変更の監視 | `other_change::window` の専用 worker | 監視登録・metadata・project の read・watcher の破棄を UI に戻さない |
| 内蔵の機器の窓のつまみ・サンプルの読み込みと前後の差し替え（ドロップ・‹ ›）・サンプル・ゾーン・レイヤー・パッドのメニュー（置き換え・外す・空にする）・プリセットの保存と読み込み（窓の一覧・ブラウザー、`preset.load`）・工場出荷の復元 | `run_command` の守られた UI dispatcher。Session の I/O は worker へ回す。落とした・ドラッグしているパスがフォルダーかは、ドロップとドラッグの 1 回ごとにパスごとに 1 回だけ metadata を読む。Drum Kit の上のドラッグでは、見込みのためにフォルダーの中の一覧（音のファイルの名、`audio_files`）もドラッグ 1 回につき 1 度だけ読む（N3-kit-1。落とした後の中はセッションが裏のジョブで辿る）。読んだ時と、ドラッグが窓へ入り直した時は、パスごとに 1 回だけ metadata（変わった時刻）を読み、変わっていれば一覧を読み直す。EQ の点のダブルクリックは、1 回目の押しの切り替えの手を同じ dispatcher の `history.undo` で取り消す。窓では Ctrl+Z と同じく worker へ回り、終わるまで入力は止まる。幕の前に打ったキーと文字は、ほかの入力と同じく積んでおき、終わった後に打った順に流す（文字はキーとは別に届くので、文字も積む。`held_input`）。幕の後は、キーも文字も捨てる | 1 手の受付と完了。値の入力中（`instruments.entry`）と機器の窓が開いている間は MCP の受付を待たせる |
| トラックの頭の音量のフェーダー（ドラッグ・←→・PageUp/PageDown・Alt か Delete で 0 dB・数の欄・右クリックの「値を入力…」「0 dB に戻す」） | ミキサーのフェーダーと同じ `run_command` の守られた UI dispatcher（`track.volume.set`）。ドラッグ 1 回を 1 手にまとめる。ファイルは読まず、Session の I/O は worker へ回す | 1 手の受付と完了。数の欄に打っている間（`head_fader.entry`）は MCP の受付を待たせる（`external_reads_preserve_a_value_typed_in_a_track_head_fader`） |
| プリセットの一覧（`preset.list`） | 窓のスレッドでは Session のキャッシュが答え、ファイルは裏のジョブが読む | キャッシュの一覧と値 |
| 離れた PC からの操作の起動・鍵・許可した PC とホストの一覧・操作の許可（UI-391、ARC-063） | 起動時は、設定の最初の読み込みの後に `background::Job`（`remote-kept-read`）が `Store::kept` で「許可が入のままか・登録したホストがあるか」を読む（読むだけで、フォルダーが無ければ作らない）。どちらかのとき、または許可を入にした・「追加」を押したときだけ、`remote::net` の専用の tokio の糸（`remote`、2 本）で装置を起動する。それまでは鍵・フォルダー・ソケット・タイマーを作らない。鍵とフォルダーの錠と両方の一覧と「ほかの PC からの操作を許可」の入・切（`accepting.json`。無い・壊れている・大きすぎるときは切）は、その糸が読む。窓は中継の設定（`remote.relay`）をメモリーから読むだけ。「取り消す」と「一覧から外す」と許可の入・切は、その糸の blocking の糸で書く（一覧や入・切を握ったまま書くので、最後の書込みに全部の変更が入る）。窓が閉じたときは、装置の終わり（相手への知らせ・錠を放す）を application FIFO で行い、終了はその完了を待つ | 受付と結果。一覧はメモリーの写しを読む。書けなかったときは理由を出す（`nothing_is_made_until_it_is_asked_for_whatever_the_settings_file_says`・`a_revocation_and_a_host_taken_off_are_saved_on_the_link_s_threads`・`a_closed_window_closes_the_device_on_the_fifo_and_frees_its_folder`・`the_permission_to_be_operated_stays_as_it_was_when_xirius_starts_again`・`a_broken_permission_file_starts_off_and_one_not_written_is_said`）。接続コードの欄に打っている間（`remote_field`）は MCP の受付を待たせる（`a_request_from_outside_keeps_a_code_half_typed_in_the_card`） |
| 離れた PC との接続の読み書き（UI-391） | 各ストリームの読み書きは `remote::net` の糸。窓は `Wire::recv` で積まれた分を待たずに取るだけ | フレームの受付。窓の手順は待たない |
| 「PC の起動時に Xirius を起動」（UI-391） | `background::Job`（`remote-login-read`・`remote-login-set`・`remote-login-repair`）。Windows は今の利用者の `Run` の値、macOS はその人の LaunchAgents のファイルと `launchctl`。窓は `login::System` を呼ばない | 入・切の結果と、変えられなかった理由 |
| ほかの PC が操作する曲（ホスト側、ARC-063） | ほかの PC の編集は `Song::run_filled`（`ensure_inline` で窓の Session の handler を拒む）でメモリーの曲に行う。保存・開く・取り込みなど worker が行う命令は、窓があるときは `io_command` から既存の Session worker。窓の無いホスト（試験・撮影）だけ、その場で `run_and_persist`。下書きと自動保存は操作されている間も `keep_beat` が続け（`paints_from_caches` で分け、`input_blocked` では止めない）、下書きを作る間に来た編集は受け付けの列で待つ（`the_host_keeps_a_draft_of_what_is_edited_from_here`）。再生・停止・位置はメモリーとエンジンへの命令だけ。音のタップの受け渡しはメモリーの slot。プリセットの一覧の問い合わせは Session のキャッシュが答える | 1 手の受付と完了 |
| ほかの PC の曲を操作する側の写し（ARC-064） | 写しの編集は `Song::run` の共通の境界でメモリー上の写しに行い、同じ引数でホストへ送る。ホストの新しい曲への作り直しも同じ。保存・開く・取り込みなどは写しでは行わず、ホストへ送るか拒む。つまみの一覧（PLG-080）の値・電源も同じ `run_command` の dispatcher | 受付と、ホストが返した曲。一覧の検索・値の欄に打っている間（`remote_field`）は MCP の受付を待たせる（`a_request_from_outside_keeps_what_is_half_typed_in_the_list`） |
| 別の PC で開いたままの曲の印（PRJ-036） | 開く前の印は 1 回ごとの専用の糸（`elsewhere::Ahead::of`）で読み、読めないフォルダーでも「中止」が効く。開いている間は Session ごとの糸（`holder::watch`）が 2 秒ごとに、曲のフォルダーの一覧と印の大きさ・時刻を見て、変わった印だけを読む。書く直前の確認は、書く worker が 1 秒まで待つ。前の PC への頼みは `remote::net` の糸 | 窓は糸が最後に見た印（`Session::taken`）と頼みの進みを、メモリーで読むだけ。下書きと印を書いて曲を離すのは曲の worker |
| 後から届いた音声（PRJ-036） | ブラウザーの「プール」と同じ 1 秒ごとの一覧の worker が、大きさと時刻を一緒に返す。読み直しと組み直しは初めの準備と同じ worker | 前の一覧と違う時だけ、組めなかったトラックのファイルを比べる |
| ほかの PC との音の受け渡し（ENG-082、ARC-064） | ホストでは聞こえている音の読み出し・Opus への変換・datagram の送信を、手元では受信・出力への受け渡し（`remote_audio::Player::pump`）と出力の開閉を、`remote::sound` の専用の糸（`remote sound out`・`remote sound in`）で行う。待つのは糸の中の `sleep` だけ。窓は糸を始めて止め（終わりは `join`）、出力の種類・溜めの上限を渡し、糸が出した位置と統計をメモリーで読むだけ。共有の mutex は写しの間だけ握る。装置を開いていなければ糸を作らない | 両側の画面を 1 歩 50 ms・200 ms の停止にしても、捨てた枠・途切れが 0（`the_host_s_sound_has_no_gap_while_both_screens_step_slowly_or_stall`）。曲の切り替え・言い渡し・切断で糸が残らない（`no_sound_thread_outlives_a_song_switched_or_the_song_taken_back`・`cut_here_while_the_host_plays_ends_both_sound_threads`） |
| クラッシュ後の専用化（PLG-022） | 窓の生成前にログと登録を照合して設定を保存。復帰・配置変更の保存は既存の Session worker、SDK の状態引き継ぎとグラフ再構築も既存の worker | 通知の待ち行列とメニューの設定値はメモリーだけの短い mutex で参照し、I/O 中は保持しない。通知の復帰操作は既存 dispatcher を使う |

recent.json、設定・プラグイン一覧・preset・ブラウザー・波形・素材・書き出し・装置・MIDI・
SDK の所有者は PRJ-029/030 と BRW-019 の worker を引き続き使う。共有 mutex の中は
メモリー上の snapshot・要求・受領の操作に限り、I/O の前に解放する。履歴 writer の
完了ゲートも pending 件数の mutex を保持しない。ゲートが閉じている間は件数を pending
に保ち、UI の照会が返るようにする。

## 結果の受け入れと終了

FIFO の read ticket を捨てると、まだ実行していない read は省く。実行中の I/O を強制停止
せず、破棄した受取先へ結果を適用しない。受付済み write は detached として残し、最後の
窓が閉じても executor が pending を確認する。I/O は返信用 mutex を保持しない。失敗と
panic は結果またはログに残し、後続の FIFO 処理を継続する。

外部変更は read 要求の保存済み fingerprint・モデル・要求番号を照合する。「読み込む」
より前の要求で届いた結果をその確認の承認には使わない。新しい保存や編集は古い read
より優先する。core の `ExternalProject` は読んだ Store と fingerprint を保持し、受け入れ
時にも照合する。履歴 step と manifest は同じ writer の FIFO に送る。再生中の Session と
SDK を read worker へ移さず、既存の通常編集の音の更新を使う。Undo は一段で行える。

recent の終了期限、曲本体の保存・未保存確認、録音の所有権と片付け、RT の制約は維持する。
停止した driver・SDK・OS 呼び出しの強制終了は行わない。停止中の所有者が資源を保持しても、
窓の callback はその資源の join・recv・I/O を待たない。

## 検出と試験

`ui-blocking-io` は UI ソースの標準ファイル API（import の alias を含む）、ファイルに
到達し得るメソッド、プロセス生成、標準出力マクロ、同期受信・待ち・join・mutex を検出する。既存の同期
アダプター・worker 内の helper・メモリーだけの同名操作には、該当する呼出し行に理由を
書く。通常画面のモジュール全体を除外しない。撮影台本そのものと `cfg(test)` の本体は
別の対象とする。新しい呼出しには別の監査が必要になる。

これは Rust 全体の呼出しグラフを証明する仕組みではない。別クレートの計測された helper
への到達も検出するため、操作別のゲート試験は `io_test::forbid_ui_io` で実際の UI callback を囲む。
`loading-probe` では本文・overlay の実描画にも同じ検査を掛ける。メモリー上の受領通知
（Peaks の peek 後、recent の空受信、writer 完了）をファイル I/O とは数えない。
writer の flush 待ちは禁止対象のままにする。

`ancillary_io` の単体試験は実 read を閉じたまま入力・tick・idle・geometry の Ack を確認し、
同じ未完了要求を繰り返しても read が一件であること、古い read の省略、write の順序と
panic 後の継続を確認する。外部変更と writer は採用・保存・完了の順序も確認する。
合否はゲートの前後関係で決め、壁時計の待ち時間は停止を検出する watchdog だけに使う。

`live_edit_window` は既存の素材・SDK・録音・設定・書き出し・装置ゲートに、寸法・版・
cleanup・グルーヴ・通知・外部監視・クラッシュ記録・更新確認・ログのゲートを加える。
私有の fixture、無音の出力、画面外の自分の窓だけを使い、PrintWindow と対象 HWND への
入力で描画・移動・resize・最小化・復帰、および再生と editor の継続を検査する。

## レビュー後の入口・継続の再監査

直接の標準 API に加え、Session の動的実行、`run_and_persist`、UI コマンドの呼び出し、
場所・更新・cleanup の既知 I/O helper を lint 対象に広げた。import の別名も展開する。
`assert!` 等の式引数、`write!` / `writeln!` の出力先、未知のマクロの入れ子と呼び出し形の
トークンも検査する。worker の名前だけでは closure を除外せず、既知の所有者と import を確認する。
各呼び出しの根拠はその行の注釈に残す。通常画面全体を除外する許可は加えていない。

`cargo run -p xirius-design-lint -- --audit-ui-io` は、許可済みのものも含む呼び出し位置を出す。
ブラウザーからトラックの境目にエフェクトを落とすと、`fx_chain.rs` は既存の
`arrange_run` を通じて `track.add.with-effect` を一度実行する。トラック作成と
インサート追加は同じ Session コマンドで処理する。

`--ui-io-inventory` の安定した集計は [ui-io-audit.tsv](ui-io-audit.tsv) に記録する。

MCP-009: 人の操作中に見るだけの Read に答える `ai/mod.rs` の `read_beside_person` で、`run_and_persist` が 1 つ増えた。窓のある通常の画面では Session の worker で読み（`saving.rs` の `read_on_worker`）、この呼び出しは窓の無い試験と offline の道だけで走る。保存はしない。

AI-038: `run_and_persist` は `project.json` を書かなくなった（`save` の引数を外した）。曲のファイルを書くのは、命令そのものが `project.save`・`project.save-as` のときだけ。窓の worker（`saving.rs` の `save_worker`）でも同じで、プラグインの状態を先に取るのは `io_command::captures` に載った命令だけになった。

UI-376: 頭の列の下端の M・S（`head_foot.rs`）は、押したときに `track.mute.clear`・`track.solo.clear` かその `restore` を、行の M・S（`track_group.rs`）と同じ `command` → `Song::run` で 1 回呼ぶ。画面の入力からだけ呼び、描画の経路には置かない。この 1 件を集計に追加した。

UI-368: ルーラーの押下処理を `press_flow.rs` に分けたため、そこでの `arrange_run`、`lock`、`seek` と `ruler_drag.rs` の `seek` を一覧に追加した。これらは既存の画面入力から実行する操作で、描画の経路には置かない。
`ui_io_inventory` の CI 試験はこの集計と実ソースを照合するため、許可済みの行に呼び出しを
足した場合も黙って増えない。行の移動だけでは更新を求めない。更新時は呼び出しの所有者を
再確認し、この表と注釈を直してから集計を取り直す。Rust 全体の型付き呼び出しグラフを
証明するものではないため、実入口のゲートと共通ヘルパーの実行拒否も併用する。

UI-359 のノート送信元では、機器のタイトルバーの入切が `instrument/window.rs` から
`plugin.note_source.enable` を 1 回呼び、送信元の一覧が `mixer/keys.rs` から
`plugin.note_source.set` / `remove` を 1 回呼ぶ。どちらも既存の `run_command` による
所有者への委譲であり、画面の描画中には呼ばない。この 2 箇所の増分を集計に反映した。

UI-359 の鍵盤操作は `instrument/window.rs` の入力処理から
`plugin.pitch_key.toggle` を `run_command` で 1 回呼ぶ。既存の所有者へ渡す経路で、
描画中や UI スレッド上のディスク I/O はない。この追加の呼び出しを集計に反映した。

| 入口からの経路 | 再監査で確認・修正した境界 | 固定した競合・継続 |
|---|---|---|
| `ai_job` → Session / SessionExt → places | 全 MCP コマンドの実行は所有者へ渡す。通常 UI の places 7 コマンドも分類する | read/write を止めた実 MCP 入口。Browser 保存との両順序、同じ項目の変更と別項目の差分統合 |
| `ai.batch` / `ai.decide` → 内側の command | `execution_targets` は token を消費せず、別名・内側の対象を解決する。権限・単回 token・rollback は Core の実行を通す | yes/no・再使用、失敗バッチのモデル復元、録音中と保持テイク中の装置変更、SDK 回収失敗時の token 保持 |
| 複合コマンド内の保存・置き換え | 保存の専用プロトコルを一般分類より先に使う。内側の保存も SDK 回収の対象にする。UI バッチ内の曲置き換え・別名保存は実行前に拒否し、個別の要求窓口を使う | 読み取りは保存フラグがあっても SDK 回収を待たない。独立 CLI の同期実行は維持 |
| マクロ → UI dispatch → Session worker → 継続 | 実 Session が戻るまで後続と group 終端を保留する。別の曲へ替わった場合は明示して停止する。保存の fork も group を引き継ぐ | 読み取り前後の複数編集、一段 Undo、次の編集との分離、失敗時の末尾停止。実窓の `macro_version_list` でも SDK/editor と後続編集を確認する |
| パレットの Read 問い合わせ・メニューの dry-run | Read や dry-run という属性だけでは I/O なしと扱わない。結果は worker からフォームへ戻す | `file.list` の実列挙を止めたパレット入口。`Song::check` の Session 分岐はメモリー上の引数検査だけ |
| MIDI 学習の置き換え → unset / set | UI で unset した直後に Session を渡す継続も除去し、2 操作を所有者で行う | 同じ複合実行の権限・完了管理を使う。通常 UI から未監査の Session handler を呼ぶ場合は `Song::ensure_inline` が拒否する |
| 更新 startup / 手動確認 → ready installer | release の受領を共通化し、不一致の ready と Ready phase を解除する | A の installer と B の回答を同時に受領しても、B の既存 Download ボタンに戻る |
| cleanup read → キャッシュ受領 → 確認窓 | 一覧の受領と表示予約を分ける。入力・コマンド・別 popup の意図で予約を無効にする | read 保持中の Esc と別 popup。遅着した一覧が後の画面を置き換えない |
| export.cancel の別プロセス向け分岐 | 自分のジョブの中止通知と、ディスク上の cancel 要求を分ける。窓から後者へ直接入る場合は拒否する | 通常の command は worker、窓の scan 中止は所有中ジョブのメモリー通知だけ |
| 開始画面の保存前の曲の削除（UI-351） → `keep::remove_draft_folder` | 確認の後に `delete_old_draft`（`is_draft_dir` の確認・`ancillary_io`・`keep.forget`）へ渡す。ロックの確認とフォルダーの削除は worker で行い、UI スレッドは結果を受け取るだけ。`keep.rs` の `exists`・`remove_dir_all`・`sleep` はこの worker の中（ファイルが掴まれている間の再試行）にある | 生きているロックの曲は消さず行を残して通知する。削除に失敗した曲も行を残して通知する（`home::delete_tests`） |
| 新しい曲の「保存しない」（PRJ-033） → `keep::trash_draft_folder` | `trash_old_draft`（`is_draft_dir` の確認・`keep.forget`）から `ancillary_io` へ渡し、OS のごみ箱への移動と掴まれている間の再試行（`exists`・`sleep`）は worker で行う。`create_dir_all`・`rename` は試験だけのごみ箱（`cfg(test)` の `draft_bin`）にある | 移せなかったときはフォルダーを残して記録する。ごみ箱へ移ることを試験用のフォルダーで確かめる（`keep::tests`） |

## 利用者の操作と遅着結果の再監査

PRJ-030 の準備結果と同じく、worker は結果を返し、採否は UI が所有する要求と世代で決める。
曲が一致するだけでは採用しない。操作を変える結果には、その操作の適用権も必要になる。

| 入口・結果 | 優先順位と採用条件 | 確認 |
|---|---|---|
| 接続 MCP → Session 引渡し | `interaction.rs` の `human_interaction_active` を受付の最初に判定し、操作中は明示的な busy を返す。保存・曲の置換・選択や表示や再生を変える Read も同じ境界を通す。見るだけの Read（`ai/mod.rs` の `LOOKS_ONLY`。`ops.list`・`ops.schema` を含む）だけは操作中も答える（MCP-009）: 曲・選択・表示・音を変えないので人の操作と食い違わず、Session は再スキャンと同じ静かな道で worker を一時だけ訪れ、画面のメニュー・パレット・ロール・鍵盤・つまみの段を閉じず、結果を画面に出さない。その間の入力は捨てずに待たせる | ノート移動・長さ変更、確定と Undo、鍵盤保持に加え、パレット検索・引数フォーム・メニューの名前変更と検索・設定・リスト検索・トラック名の確定済み文字と IME 未確定文字を保持し、終了後の再試行が成功する。楽器窓を開いた間などに見るだけの Read が答え、同じ状態を保ち、書くコマンドは busy で断る |
| 初回下書き・外部変更の自動採用 | 同じ操作中判定を共有する。文字入力・フォーカス中の数値欄、実 drag・pan・ruler・各境界やミキサー・ブラウザーの drag、鍵盤、開いたメニュー・設定・楽器やプラグイン窓、OS ファイル選択は開始・採用を待つ | 入力・表示・pointer の所有者をまとめた拒否試験。外部変更は既存の request 番号・model・保存 fingerprint の照合も維持 |
| グルーヴ read → 自動選択 | `Intent::accepts` に曲・世代・要求時の editor と設定・外部グルーヴの照合を集約。後の設定操作・editor 選択・再ドロップは古い適用権を失わせる | Groove(false)、Clip、Preset、External、同じ値へ戻す操作、editor の再選択。古い成功も失敗も新しい設定・通知を上書きしない |
| OS ファイル・フォルダー・設定の選択 | 3つの native prompt 継続を `PickerIntent` の曲と世代で照合する。古い返答は新しい予約を解除しない。選択中の MCP と自動採用も保留する | 古い返答と新しい予約の競合、曲の置換後の返答拒否、終了後の予約解除を OS の窓なしで確認 |
| Browser 設定再読込 | 保存先に加え、要求時の編集世代を照合する。後の設定操作があれば古い成功・失敗を捨て、受付済み保存の後に再取得する | 応答が完成した後の A→B→A 操作でも古い値を採らない。保存後の再読込で未読の別項目も保持する |
| Browser の場所追加 → タブ・フォルダー選択 | 追加の受付時に選択世代を保持し、再試行時も変えない。場所の登録と、その場所の自動選択を分ける | 後の移動・同じ場所への戻り・ファイル選択を維持する。利用者の操作がない複数追加は従来どおり最後の追加先を選ぶ |
| Browser 一覧・波形 | 既存の保存先・モデル・要求世代を照合する | BRW-019 の停止ゲートを維持し、データの到着だけで別の選択へ戻さない |
| drawer / side 寸法 | 要求時の値と、要求後に操作した印の両方を照合する | 後から変更し同じ寸法へ戻した場合も古い read を採らない既存試験を維持 |
| インサートのコピー・貼り付け → プラグインの状態の問い合わせ → 継続（MIX-045） | `insert_states.rs` が命令を `Wait` に置き、毎フレーム答えを見る。UI のスレッドでは待たない。答えか `PULL_WAIT` の後に、`inserts_read` を立てて同じ命令を `arrange_run` に 1 回だけ通す。遅れた答え・誤りの答えはそのプラグインだけ外し（隔離）、答えたものは使う。コピーは曲と履歴を変えず、答えをクリップボードの写しにだけ入れる。貼り付けは答えをカーソルの位置の曲へ手を増やさずに入れ（`collect_pulled_in_place`）、貼り付けの 1 手だけを残す。断られる貼り付けは dry run で先に分かり、問い合わせずに断る。曲を離れる・窓を閉じるときは待ちを先に終えて命令を走らせ、別の道で曲が替わったときは待ちを捨てる（待つ間に積んだ入力も捨てる）。待つ間の入力は `held_input.rs` に積み、終わった後に順に流す（短い保存の幕の前と同じ）。マクロの手順は、待ちの後にその手順として走り、マクロはそれを待って続く。待ちの後に走れなかった命令は誤りとして言い、マクロなら止める。待ちを早く終えても、この処理の中のプラグインは読む | 専用ホストとこの処理の中の試験用 VST3 で、今の状態の写し・コピーで手・未保存・やり直しが変わらない・断られる貼り付けで手が残らない・待つ間に打った文字・1 手の取り消し・待ちを早く終えたとき（この処理の中のプラグインは読む）・ホストが落ちたとき（答えたものは使う）・窓を閉じるとき・曲が替わったとき（積んだ入力も捨てる）・マクロの中のコピー・貼り付けと走れなかったとき・組み込みだけのとき（`insert_states_tests`） |
| MIDI・音の準備・更新・cleanup | MIDI と準備は所有者の世代、更新は channel と installer の候補、cleanup は曲・model・popup intent を照合する | 既存の採否判定を再確認。更新の手動再確認は startup も含む `asking()` が直列化し、後の要求が古い回答に追い越されない |

lint は標準 API の関数値参照（別名や callback への受け渡しも含む）と、Read / Write・同期受信・
lock / join の標準 UFCS 表記も検出する。集計はこの**名前ベースの走査で見つかった直接境界**であり、
任意の trait 実装・別クレートの helper の内部変更や全入口の安全性を証明しない。
helper の本体だけが変わる場合も件数照合では検出できないため、所有者を制限する実行境界と、
実入口の停止ゲート・採否の回帰試験を併用する。

文字入力の所有者は `interaction.rs` に置く。GPUI の登録・文字更新・未確定文字の解除は
同じ `ImeTarget` を使い、列挙型の分岐は全種類を記述する。数値欄と検索欄を含む外部要求の保護も
このモジュールで決める。通常のトラック選択や表示中の録音パネルだけでは操作中にしない。
保存失敗の通知だけで明示的な MCP の再試行を拒否しない。外部変更の自動採用は、
同じモジュールの `other_busy` で従来どおり警告中も待つ。
`interaction_coverage` 試験は UI の入力型（Field・Typing・Form・Ask・Search・Palette・PickList）、
その use/type 別名、query・marked・typing・naming の保持箇所とネイティブ入力 handler を構文木から集計し、
既存の構造体への欄追加も検出する。追加時は操作中の保持試験と中央の保護条件を確認して一覧を更新する。
Screen 内に文字更新の独自分岐を戻す変更も試験で拒否する。この走査は任意の自作型の意味を推論するものではない。
新しい入力実装は共通の入力型と ImeTarget を使い、別の型や handler を導入するときは検出対象と保持試験も追加する。

### 独立した機器窓と CE（UI-337 / MIX-046）

`device_window.rs` の文字入力は main の `Screen` と同じ `Studio::ime_target`・
`ime_replace`・`ime_unmark` を使う。機器の数値欄の確定文字と未確定文字は Studio に保持し、
独立窓の callback が表示範囲を戻した後も外部要求から保護する。独立 CE は popup を
GPUI のビューに保持するため、開いている間は `human_interaction_active` の対象にする。
MCP の Read が busy を返して入力と CE を保ち、閉じた後の再試行が成功する試験を加えた。
入力経路の監査は `Screen` と `DeviceWindow` の両方を走査する。

VST 共通バーからの電源・プリセット読込・Sidechain の3か所の `run_command` は、
既存のコマンド分類と所有者への引渡しを通る。プラグインの GUI スレッドは操作をキューへ
報告するだけであり、本体の UI でプラグインやディスクの応答を待たない。
プリセット一覧も既存の非同期読込の結果を使う。`ui-io-audit.tsv` の追加3件はこの経路である。

### 窓試験の設定 fixture（UI-322）

`screen.rs` の起動時の試験用設定は、`Song::run` の直接呼び出しから
`Studio::run_command` に変更した。設定の永続化は既存の所有者ワーカーへ渡し、
fixture は完了を待ってから画面を検査する。集計の `run` 1件を `run_command` 1件へ
置き換えたもので、窓のスレッドに新しい I/O を追加していない。

### トラックブラウザー（BRW-017、2026-11-08）

共通索引・お気に入り・保存・Factory から User へのコピー・適用の
`browser.preset.*` は `io_command::handles` で曲の所有者へ渡す。
保存時のプラグイン状態は同じ `captures` 境界で問い合わせる。
`browser_presets.rs`、`context/ask.rs`、`context/browser.rs`、
`instrument/presets.rs`、`instrument/window.rs`、`studio.rs` に追加した `run_command` は
この経路であり、画面側は完了した索引を受け取り木を組み立てる。
保存窓を開く際の索引更新も同じ経路を使い、画面からファイルを読まない。
名前・新しいフォルダーの入力は既存の Ask / Field / ImeTarget を共有する。
`every_session_command_the_screen_sends_reaches_the_owner` と共通索引・保存・
適用の試験で入口を確認し、`ui-io-audit.tsv` を更新した。

UI-370 では、トラックプリセットを落とす処理を `arrange_run` に通す。
境目に落とした位置とプリセットを一つのコマンドで渡し、Undo 一回で取り消せる。

### 設定の移行読み込みと独立窓のプリセット境界（BRW-001 / UI-337、2026-11-09）

`places::load` は移行を含む `places::load_migrated` に変わり、呼び名を監査名へ
加えて `browser_prefs_io.rs`・`browser_prefs_save.rs` の両行を `places :: load_migrated`
として集計した。経路・直列化・worker への引渡しは変わらない。
`context/browser.rs`・`studio.rs` で減った `run_command` と `instrument/window.rs` で
増えた 1 件は、プリセット一覧・ファイルの読み込みを独立窓の経路に集めた結果であり、
いずれも既存の守られた UI dispatcher と所有者への引渡しである。

### Drum Kit のパッドの出力先（PLG-069、2026-11-16）

Output の選択は `studio.rs` の `run_command` から曲の所有者へ渡す。
バスの作成とパッドの行き先の変更は一つの命令で行い、画面からファイルを読まない。
追加した `run_command` 一件を `ui-io-audit.tsv` に反映した。

### 外部プラグインの実行経路（PLG-078、2026-11-18）

アプリ内実行に伴うクラッシュ記録からの隔離変更と通知の処理を外した。
`crash_reports.rs` のロック 3 件と `toast.rs` の命令 1 件が減った。
既存のホストの停止表示と手動再起動の命令は残る。

### ホストの窓の通知と一覧の照会（UI-364、2026-11-19）

ホストの受信スレッドは窓の操作を積んで画面を起こす。`screen.rs` の `recv_timeout` は
GPUI の background executor でだけ待ち、画面スレッドは積まれた操作を取り出すだけにする。
上限は閉じた窓の監視タスクを終わらせるためのもの。一覧の進み具合は 100 ms ごとに
照会し、表示する値が変わったときだけ描き直す。毎フレームのプリセット照会を外した
結果、`ui-io-audit.tsv` の `mixer/scan.rs` の命令が 1 件減った。

### MCP の接続情報の保存（MCP-007、2026-11-20）

`ai/endpoint.rs` のファイル読書き・権限設定・ファイルロック・置換は、
`ai/serve.rs` の起動ワーカー内で実行する。「作り直す」も同じ経路を使い、
画面は完了を受け取って接続情報と待受を交換する。画面の callback では保存を待たない。
同期起動の入口は試験だけに限定したため、`ai/serve.rs` の本体のロック集計は 1 件減る。
保存・再読み込み・権限・使用中ポート・更新と、起動を待たない既存の試験で境界を確認する。
