# voice-desk

[Irodori-TTS](https://github.com/Aratako/Irodori-TTS)（[ComfyUI-IrodoriTTS](https://github.com/Aratako/ComfyUI-IrodoriTTS) 経由）および MioTTS などの外部音声合成エンジンを使い、ブラウザから試聴・話者管理・台本生成・保存を行うための Rust + Svelte 5 サーバーです。

声（モデル・話し方・お手本の音声の組）を話者として登録しておくと、どのセリフも同じ声で生成できます。複数の話者のセリフを台本としてまとめて生成し、続けて聞いたり、1 本の WAV や ZIP で保存したりできます。
Irodori-TTS の推論は標準 ComfyUI API（ComfyUI 本体または `comfy-router`）経由で行い、Rust のサーバーが生成した音声を SQLite の記録と WAV ファイルで管理します。

## 必要なもの

- Linux (x86_64)
- `ffmpeg`（話速・末尾無音の加工、参照音声の WAV 変換、台本の結合に使用）
- 稼働中の ComfyUI（`ComfyUI-IrodoriTTS` 導入済み）または `comfy-router`（既定 URL: `http://127.0.0.1:8187`）
- ソースからビルドする場合は Rust 1.96 以降と Node.js 24

## 起動と設定

```sh
npm --prefix client ci
npm --prefix client run build
cargo build --locked --release
./target/release/voice-desk --config config.yaml --state ./state
```

設定ファイル（既定: `$XDG_CONFIG_HOME/voice-desk/config.yaml` または `~/.config/voice-desk/config.yaml`）で待ち受けポートと接続先エンジンを指定します。

```yaml
port: 7860
engines:
  irodori:
    url: http://127.0.0.1:8187
    enabled: true
  mio-tts:
    url: http://127.0.0.1:7862
    enabled: false
```

`voice-desk --check config.yaml` で設定ファイルを事前検証できます。起動後、`http://<サーバーのアドレス>:7860` をブラウザで開きます。

| 環境変数 | 既定 | 内容 |
| --- | --- | --- |
| `PORT` | `7860` | 待ち受けるポート（`config.yaml` の `port` より優先） |
| `IRODORI_ENGINE_URL` | `http://127.0.0.1:8187` | Irodori-TTS 用 ComfyUI / `comfy-router` の URL（`engines.irodori.url` より優先） |
| `MIO_TTS_URL` | 未設定 | MioTTS の URL（`engines.mio-tts.url` より優先） |
| `LOG_LEVEL` | `info` | `off`・`error`・`warn`・`info`・`debug`・`trace` |

動画制作などのスクリプトからは `POST /api/speech` で文章と登録した話者（`voice_id`）を送ると WAV が返ります。
仕組みは [docs/architecture.md](docs/architecture.md)、HTTP API は [docs/api.md](docs/api.md) にあります。

画面と API に認証はありません。家庭内 LAN など、信頼できる利用者だけが届く範囲で公開してください。

## 使い方

### 声を登録する

メニューの「声の登録」で、作り方を選んで話者を登録します。話者名・モデル・登録後の話し方・お手本の音声が 1 組になり、登録後に変えられるのは名前だけです。音声やモデルを変えたいときは別の話者として登録します。

- 新しい声を作る: 声の説明を書く（空欄ならおまかせ）と、共通のサンプル文章で候補を作ります。候補を聞いて 1 つ選びます。
- 手元の音声をそのまま使う: 1〜120 秒の音声ファイルをそのまま使います。10 秒未満は声の再現が不安定になる場合があります。任意で短い文章をテストできます。
- お手本＋話し方で作る: お手本の音声に話し方の指定を加えて候補を作り、選びます。

お手本には自分の声か、本人の同意を得た声を使ってください。
生成履歴の音声も「話者に登録」から登録でき、その生成のモデルと話し方を引き継ぎます。

Irodori-TTS のモデルは標準・Anime・MF（高速）・Large（通常・INT8・INT4）から選びます。MF は計算回数 4 回で高速に生成できます。Large の INT8・INT4 は NVIDIA GPU 専用で、INT4 は RTX 30 シリーズ以降が目安です。

### 台本を作る

「音声作成」の画面で、セリフのカードごとに話者・文章・話速（0.75〜1.50 倍）・末尾の無音（0〜10 秒）を指定します。
カードは 1000 枚まで追加・複製・削除でき、左端のつまみをドラッグするか、つまみで Alt+↑／↓ を押すと並べ替えられます。
長いセリフは推定秒数が赤くなり、はさみのボタンで文の切れ目から分割できます。
カードの絵文字ボタンから、文章のカーソル位置へ感情や効果の絵文字を入れられます。
入力は自動でサーバーに保存され、別の端末やブラウザで開いても続きから編集できます。

「未生成・変更分を生成」で、まだ音声が無いカードと、音声を作った後に文章・話者・話速・無音・生成設定を変えたカードを生成します。生成はサーバーで 1 件ずつ進むため、ブラウザを閉じても止まりません。できた音声は生成履歴にも残ります。

「連続再生」「選択から再生」で台本の順に聞き、「つなげて保存」で 1 本の WAV、「個別にZIP」でカードごとの WAV をまとめて保存します。ファイル名の付け方と、ZIP に文章（TXT）も入れるかは「オプション」で選びます。

### 生成履歴と ★

生成した音声は「生成履歴」の画面で再生・ダウンロード・削除でき、話者名で絞り込めます。気に入った音声には ★ を付けます。
一括削除は、★ を付けた音声、話者の登録に使った音声、台本で使っている音声を残し、ほかの生成の記録と WAV をまとめて消します。

### 読み辞書

「読み辞書」の画面で表記と読み方を登録し、音声作成の画面の「読み辞書を使う」で使う／使わないを切り替えます。

## ファイルの置き場所

状態ディレクトリ（`--state`、既定 `$XDG_STATE_HOME/voice-desk` または `~/.local/state/voice-desk`）配下に以下を保存します。

| 場所 | 内容 |
| --- | --- |
| `voice-desk.sqlite3` | 生成の記録・話者・参照音声・台本・キュー・読み辞書 |
| `audio/` | 生成した WAV ファイル |
| `voices/` | 話者の参照音声（WAV に変換した複製） |
| `references/` | アップロードした参照音声 |
| `tmp/` | 加工中の一時ファイル |

## 開発

commit の前に、手元で `./bin/verify`（または次の個別コマンドすべて）を通します。GitHub Actions は tag 駆動のリリースビルドのみを行います。

```sh
./bin/verify
```

個別に実行するときは次のコマンドを使います。

```sh
npm --prefix client ci
npm --prefix client run format:check
npm --prefix client run check
npm --prefix client test
npm --prefix client run build
npm --prefix client run lint:design
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --locked
```

Rust の単体・結合・実ブラウザテストはすべて純 Rust のモック ComfyUI / MioTTS サーバーを使うため、GPU や外部推論サーバー無しで完結します。
実ブラウザ検証（`tests/page.rs`）は `bin/browser` でバージョン固定の `chrome-headless-shell` を `~/.cache/chrome-for-testing` へ初回のみ取得し、1 ブラウザ上の並列 `BrowserContext` で実行します（既存のブラウザへ接続したい場合は `CHROME_CDP_URL=ws://...` を指定できます）。
話者の音声変換と台本書き出しのテストには `ffmpeg` が要ります。

## ライセンスとクレジット

MIT License です（[LICENSE](LICENSE)）。

- 音声合成エンジン・ベースモデル：[Aratako / Chihiro Arata](https://github.com/Aratako/Irodori-TTS)
- Anime モデル：[phasefield-audio](https://huggingface.co/phasefield-audio/Irodori-TTS-v4.1-Anime)
- MF モデル：[Aratako / Irodori-TTS-v4.1-Small-MF](https://huggingface.co/Aratako/Irodori-TTS-v4.1-Small-MF)
- Large モデル：[Irodori-TTS-v4-Large](https://huggingface.co/Aratako/Irodori-TTS-v4-Large)・[Irodori-TTS-v4-Large-Quantized](https://huggingface.co/Aratako/Irodori-TTS-v4-Large-Quantized)。
  MIT License ではなく、[Gemma 利用規約](https://ai.google.dev/gemma/terms)と[禁止用途ポリシー](https://ai.google.dev/gemma/prohibited_use_policy)が適用されます。

本人の同意なしに声を複製して公開すること、なりすまし、人をだます目的での使用や誤情報の拡散は禁止です。
禁止事項・免責事項は画面の「クレジット・利用条件」と、
[ベースモデル](https://huggingface.co/Aratako/Irodori-TTS-v4.1-Small#license--ethical-restrictions)・
[Anime モデル](https://huggingface.co/phasefield-audio/Irodori-TTS-v4.1-Anime#license)・
[MF モデル](https://huggingface.co/Aratako/Irodori-TTS-v4.1-Small-MF)の利用条件を確認してください。
