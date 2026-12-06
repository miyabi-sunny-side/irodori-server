# 構成

voice-desk は Rust (axum) のサーバーと Svelte 5 の画面、外部 TTS バックエンドでできています。

```text
ブラウザ ── HTTP ── voice-desk (Rust)
                     ├─ <state>/voice-desk.sqlite3    生成の記録・話者・参照音声・台本・キュー・読み辞書
                     ├─ <state>/audio/*.wav           生成した音声
                     ├─ <state>/voices/*.wav          話者の参照音声 (WAV に変換した複製)
                     ├─ <state>/references/*          アップロードした参照音声
                     ├─ ComfyUI HTTP/WS API (engines.irodori.url)
                     │   └─ comfy-router / ComfyUI (ComfyUI-IrodoriTTS ノード群)
                     └─ MioTTS HTTP API (engines.mio-tts.url、任意)
```

## Irodori-TTS バックエンド (ComfyUI API)

`IrodoriBackend`（`src/backend.rs`・`src/engine.rs`）は標準 ComfyUI HTTP/WebSocket API を話す純 Rust クライアントです。ComfyUI 本体と `comfy-router`（既定 `http://127.0.0.1:8187`）のどちらにもそのまま接続できます。

- 能力確認は `GET /object_info/IrodoriTTSGenerate` と `GET /system_stats` から利用可能な機器（`cuda` / `cpu`）・精度（`bf16` / `fp32`）・GPU 世代を取得します。モデル定義（`src/generation.rs` の `MODELS`）と絵文字パレット（`EMOJI_PALETTE`）は Rust 側が保持しているため、起動直後から画面の一覧・入力補助が欠けません。
- `clone`・`both` モードでは参照音声ファイルを `POST /upload/image`（`type=input`、`subfolder=irodori_references`、`overwrite=true`）で内容ハッシュ名のファイルとして配置し、`IrodoriTTSLoadReferenceAudios` ノードへ順序どおりに渡します。複数ファイルの参照にも対応します。
- `GenerateRequest::build_comfy_workflow` が 1 回の `POST /prompt`（正規形 UUID v4 の `prompt_id` と `client_id`）に、候補数分の `IrodoriTTSGenerate` と `IrodoriTTSSaveAudio`（WAV 16-bit）ペアをまとめて投入します。候補 `i` は `base_seed + i` を使い、同一プロンプト内でロード済みモデルを再利用します。`mode` は `auto` → `text`、`design` → `text_caption`（caption 空欄時は `text`）、`clone` → `text_reference`、`both` → `text_caption_reference`（caption 空欄時は `text_reference`）に対応します。
- 完了待ちは `/ws?clientId=<uuid>` へ接続できる場合に WebSocket イベント（`executing` / `execution_success` / `execution_error` / `execution_interrupted`）と `/history/{prompt_id}` ポーリングを併用します。`comfy-router` など `/ws` を持たない経路では即座に `/history/{prompt_id}` と `/queue` 監視へ切り替わります。完了後、`outputs[save_i].audio[0]` を `GET /view` で取得します。
- 実行中テイクがキャンセルされたときは、進行中のフューチャーがドロップされると `PromptInterruptGuard` が自動で `POST /queue`（削除）と `POST /interrupt`（`{"prompt_id": ...}`）を送ります。`POST /api/unload` は `POST /free`（`{"unload_models": true, "free_memory": true}`）を送ります。
- ComfyUI へ接続できない場合や `IrodoriTTSGenerate` ノードが無い場合は `503`、実行エラーや途中切断は `502`（`log` に例外トレースや詳細を添付）として返します。
- 読み辞書の置換・話速・末尾の無音・SQLite 記録・最終 WAV 保存はすべて voice-desk サーバーが持ちます。ブラウザを閉じても生成は最後まで進み、記録されます。

## 記録とファイルの整合

生成では、バックエンドから受け取った WAV を `<state>/tmp/<batch>/` に一時名で書き、話速や末尾の無音を変える場合は `ffmpeg` の `atempo`・`apad` で一時ファイルに書き出します。
仕上がった WAV を `<state>/audio/<batch>_<候補番号>.wav` へ移し、その後に全候補の記録を 1 つのトランザクションで確定します。
記録に失敗したら移したファイルを消します。`<state>/tmp/<batch>/` は成否にかかわらず消します。

削除では、先に記録を消してからファイルを消します。ファイルを消せなかった場合は `file_errors` に残し、履歴の画面に表示します。

## 話者・キュー・台本

話者（`voices` テーブル）は名前・エンジン・モデル・話し方・プリセット・参照音声の組で、名前だけを `revision` 付きで変えられます。
参照音声は登録時に `ffmpeg` で WAV に変換して `<state>/voices/` へ複製し、長さ（1〜120 秒）を WAV のヘッダーから測ります。削除は印を付けて一覧から外すだけで、参照音声ファイルは残します。

非同期ジョブと複数テイク（`jobs` / `takes` テーブル）はバックグラウンドのキューワーカーが 1 件ずつ実行し、`/api/hold` の一時停止と `POST /api/speech` との排他制御を SQLite と GPU ゲートで調停します。サーバー再起動時に `running` のまま残っていたテイクは自動で `queued` へ戻します。

台本は単一台本（`script` テーブル）およびラベルごとの複数台本（`scripts` テーブル）を `revision` 付きで保存します。結合 WAV は `ffmpeg` の `concat`、ZIP は無圧縮で作ります。

## データベースの移行

`PRAGMA user_version` でスキーマバージョンを判定し、起動時に順に移行します。`irodori.sqlite3` がある環境では初回起動時に `voice-desk.sqlite3` へ移行します。

## 読み辞書

読み辞書は SQLite の `dictionary` テーブルにあります。データベースを新しく作るときだけ `config/reading_dictionary.json` があれば取り込みます。元の JSON は変更しません。

## 公開範囲

家庭内 LAN での利用（level-1）を前提とし、サーバーにも接続先エンジンにも認証はありません。アプリは次を守ります。

- 外部コマンド（`ffmpeg`）は引数の配列で呼び、shell を通しません。
- 保存するファイル名はサーバーが決めます。アップロード時のファイル名は表示にだけ使います。
- 参照音声は拡張子を限定し、50MB までにします。
- SQL はすべてパラメーターで渡します。
