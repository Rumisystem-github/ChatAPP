# るみチャットクライアント (Rust + GTK4)

C版 `chat-client.c` のRust移植。クロスコンパイルを楽にするためのRust化。

## ビルド

GTK4開発パッケージ (4.8以降。選択可能ラベルに必要) とOpenSSL開発パッケージが必要。
libadwaitaは使わず、素のGTK4で実装している。

```
cargo build --release
./target/release/rumichat
```

依存は gtk4 (0.10系。glib / gio / gdk / pango / cairo / gdk-pixbufは再エクスポートを使う) と openssl のみ。
rustc 1.85以降でビルドできる想定 (`rust-version = "1.85"`)。

### クロスコンパイルメモ

- Rust自体は `rustup target add <target>` + `cargo build --target <target>` で
  クロスコンパイルできるが、GTK4とOpenSSLはネイティブライブラリなので
  ターゲット用のGTK4/OpenSSL開発ファイルとpkg-configの向き先
  (`PKG_CONFIG_PATH` / `PKG_CONFIG_SYSROOT_DIR` / `PKG_CONFIG_ALLOW_CROSS=1`) が要る
- Windows向けはMSYS2のUCRT64環境でネイティブビルドするのが一番楽
  (gtk4とopensslのパッケージを入れて `cargo build --release`)
- macOS向けはHomebrewのgtk4とopenssl@3を入れてネイティブビルド

## 機能 (C版から移植済み)

- 起動フロー: 設定ディレクトリはLinux `~/.config/rumichat` (0700、XDG_CONFIG_HOME対応)、
  macOS `~/Library/Application Support/rumichat`、Windows `%APPDATA%\rumichat`、TPM無し警告 (初回のみ)、
  RuAuth (ブラウザ承認→Ed25519鍵生成→login→TOKEN/FINGERPRINT保存→自己再起動)、
  TPM封印 (Linuxのみ、`TPM1` 形式、tpm2-tools使用、C版と互換。
  Windows/macOSは平文保存+初回警告)、
  `GET /api/session/self` 認証確認、ストリーミング接続後にメイン画面
- SessionLogin署名 (署名対象はクエリ込みpath)、RSDF読み書き (`src/rsdf.rs`、C版とバイト互換)
- DM一覧・グループ一覧・部屋一覧、履歴 (最新50件を初期表示、BEFORE_IDページングで上端スクロール時に過去分を50件ずつ)、
  送信・編集・削除、DM作成 (UID→lookup→POST /api/dm)、グループ作成・参加申請・
  承認/拒否、部屋作成 (☰メニュー)、承認待ち一覧
- グループ部屋では部屋名の横にメンバーアイコンを並べ、オンライン/オフラインを
  アイコンの濃さと状態ドットで表示 (名前と状態はツールチップ、`USER_STATUS` EVENTで
  リアルタイム更新、再接続後に一覧を取り直して同期。DMでは出さない)
- 送信ダミー表示 (薄い色、EVENTで本物と差し替え、ID対応付け+FIFO)、
  編集・削除もEVENT反映のみ
- ストリーミングEVENT新形式 (`GROUP{ID}` / `ROOM{ID}` / `MESSAGE{ID, NEW_TEXT}`、
  DMは `DM{PEER_USER_ID}`)、未知DM相手の自動登録、未読件数、再接続
  (3秒から倍々で上限60秒、PING 30秒間隔、無応答2窓で切断、認証否認で停止、
  再接続後に一覧と履歴を取り直し)
- 上矢印キー編集 (最新の自分のメッセージ→上矢印で遡る、書き換え後は遡らない、
  下矢印で戻る、Escキャンセル、決定で薄色ダミー表示、ダミー編集は本物到着後PATCH)
- URLリンク化+パーセントエンコード/punycodeのデコード表示、コピー時は元URLへ復元、
  長文・長URLの折り返し (ウィンドウが膨らまない)
- UDEV Gothic (アプリ全体。Regular/Boldを同梱し、配布物では `share/fonts`、
  開発時はリポジトリ直下の `fonts` から起動時に登録する。
  フォント自体はSIL OFL 1.1、`asset/font/LICENSE-UDEVGothic.txt` 参照)
- ユーザーアイコン・表示名 (アカウントBEから取得してキャッシュ、丸切り抜き、
  失敗時は色丸+頭文字)、右上の自分枠、アプリアイコン (`icon.png`)
- 空・空白のみ送信ブロック、統一エラー表示
- 添付ファイル (入力欄の+ボタンから複数選択、送信時に分割アップロードしてから送信。
  1ファイル1GiBまで、最大128個。画像はメッセージ内に表示してクリックで原寸、
  それ以外はリンク表示。アップロード進捗は送信ダミーに表示)
- 設定ウィンドウ (⚙ボタン): 「チャット」カテゴリで送信キー (Enter / Ctrl+Enter。
  macOSでは⌘+↵) と改行キー (Shift+Enter / Enter / Ctrl+Enter。macOSでは⇧・↵・⌘表記) を
  選べる。選択は設定ディレクトリのSQLite (`rumichat.db` のSETTINGテーブル) へ保存され、再起動後も効く。設定・ログ・添付キャッシュ情報はこのDBに記録し、METAテーブルのDBバージョンでマイグレーションする。
  送信と改行が同じキーになる組み合わせを選ぶともう片方が自動でずれる。
  「情報」カテゴリにアプリバージョンを表示

## 環境変数

C版と同じ: `RUMICHAT_CONFIG_DIR` / `RUMICHAT_ACCOUNT_URL` / `RUMICHAT_CHAT_URL` /
`RUMICHAT_STREAM_HOST` / `RUMICHAT_STREAM_PORT` / `RUMICHAT_STREAM_TLS` (0で平文) /
`RUMICHAT_BROWSER_CMD` / `RUMICHAT_TPM_DEVICE` (noneでTPM無し)

## 未移植・差分

- ファイル送信は未対応 (C版も未対応)
- テスト用環境変数 `CHAT_CLIENT_TEST_*` は移植していない
- 実サーバーE2E・TPM経路は未検証 (C版も未検証)。ビルドとRSDFテスト13件は確認済み
