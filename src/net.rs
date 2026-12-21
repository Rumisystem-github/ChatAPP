//通信層:HTTP(RSDF)・SessionLogin署名・RuAuth・ストリーミング
//C版chat-client.cの通信まわりとワイヤ互換
use crate::rsdf::{self, Value};
use openssl::hash::{hash, MessageDigest};
use openssl::pkey::PKey;
use openssl::sign::Signer;
use openssl::ssl::{SslConnector, SslMethod, SslStream, SslVerifyMode};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone)]
pub struct Config {
	pub account_url: String,
	pub chat_url: String,
	pub stream_host: String,
	pub stream_port: u16,
	pub stream_tls: bool,
	pub config_dir: PathBuf,
}

impl Config {
	pub fn load() -> Config {
		let dir = env_nonempty_os("RUMICHAT_CONFIG_DIR")
			.map(PathBuf::from)
			.unwrap_or_else(default_config_dir);
		Config {
			account_url: env_url("RUMICHAT_ACCOUNT_URL", "https://account.rumiserver.jp"),
			chat_url: env_url("RUMICHAT_CHAT_URL", "https://chat.rumiserver.jp"),
			stream_host: std::env::var("RUMICHAT_STREAM_HOST")
				.ok()
				.filter(|value| value.is_empty() == false)
				.unwrap_or_else(|| "chat.rumiserver.jp".to_string()),
			stream_port: std::env::var("RUMICHAT_STREAM_PORT")
				.ok()
				.and_then(|v| v.parse().ok())
				.unwrap_or(3201),
			stream_tls: std::env::var("RUMICHAT_STREAM_TLS").map(|v| v != "0").unwrap_or(true),
			config_dir: dir,
		}
	}
}

fn env_nonempty_os(name: &str) -> Option<std::ffi::OsString> {
	std::env::var_os(name).filter(|value| value.is_empty() == false)
}

#[cfg(windows)]
fn default_config_dir() -> PathBuf {
	if let Some(app_data) = env_nonempty_os("APPDATA") {
		return PathBuf::from(app_data).join("rumichat");
	}
	if let Some(home) = env_nonempty_os("USERPROFILE") {
		return PathBuf::from(home)
			.join("AppData")
			.join("Roaming")
			.join("rumichat");
	}
	PathBuf::from(".rumichat")
}

#[cfg(target_os = "macos")]
fn default_config_dir() -> PathBuf {
	if let Some(home) = env_nonempty_os("HOME") {
		let home = PathBuf::from(home);
		//旧版の~/.config/rumichatを使っていた場合はTOKENを置き去りにしない
		let legacy = home.join(".config").join("rumichat");
		if legacy.exists() {
			return legacy;
		}
		return home
			.join("Library")
			.join("Application Support")
			.join("rumichat");
	}
	PathBuf::from(".rumichat")
}

#[cfg(not(any(windows, target_os = "macos")))]
fn default_config_dir() -> PathBuf {
	if let Some(xdg_config) = env_nonempty_os("XDG_CONFIG_HOME") {
		let xdg_config = PathBuf::from(xdg_config);
		//XDG仕様では相対パスは無効
		if xdg_config.is_absolute() {
			return xdg_config.join("rumichat");
		}
	}
	if let Some(home) = env_nonempty_os("HOME") {
		return PathBuf::from(home).join(".config").join("rumichat");
	}
	PathBuf::from(".rumichat")
}

//添付ファイル等のキャッシュ置き場
pub fn cache_dir() -> PathBuf {
	if let Some(dir) = env_nonempty_os("RUMICHAT_CACHE_DIR") {
		return PathBuf::from(dir);
	}
	default_cache_dir()
}

#[cfg(windows)]
fn default_cache_dir() -> PathBuf {
	if let Some(local_app_data) = env_nonempty_os("LOCALAPPDATA") {
		return PathBuf::from(local_app_data).join("rumichat").join("cache");
	}
	if let Some(home) = env_nonempty_os("USERPROFILE") {
		return PathBuf::from(home)
			.join("AppData")
			.join("Local")
			.join("rumichat")
			.join("cache");
	}
	std::env::temp_dir().join("rumichat-cache")
}

#[cfg(target_os = "macos")]
fn default_cache_dir() -> PathBuf {
	if let Some(home) = env_nonempty_os("HOME") {
		return PathBuf::from(home)
			.join("Library")
			.join("Caches")
			.join("rumichat");
	}
	std::env::temp_dir().join("rumichat-cache")
}

#[cfg(not(any(windows, target_os = "macos")))]
fn default_cache_dir() -> PathBuf {
	if let Some(xdg_cache) = env_nonempty_os("XDG_CACHE_HOME") {
		let xdg_cache = PathBuf::from(xdg_cache);
		if xdg_cache.is_absolute() {
			return xdg_cache.join("rumichat");
		}
	}
	if let Some(home) = env_nonempty_os("HOME") {
		return PathBuf::from(home).join(".cache").join("rumichat");
	}
	std::env::temp_dir().join("rumichat-cache")
}

fn env_url(name: &str, default: &str) -> String {
	let value = std::env::var(name)
		.ok()
		.filter(|value| value.is_empty() == false)
		.unwrap_or_else(|| default.to_string());
	value.trim_end_matches('/').to_string()
}

//---------- 乱数・base64・hex ----------
pub fn random_bytes(count: usize) -> Vec<u8> {
	let mut buf = vec![0u8; count];
	//Windowsには/dev/urandomが無い。失敗時にゼロ列を認証IDやnonceへ
	//使う方が危険なので、OpenSSLの乱数生成に失敗したら止める
	openssl::rand::rand_bytes(&mut buf).expect("乱数生成に失敗");
	buf
}

const BASE64_TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
	let mut out = String::new();
	for chunk in data.chunks(3) {
		let b0 = chunk[0] as u32;
		let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
		let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
		let n = (b0 << 16) | (b1 << 8) | b2;
		out.push(BASE64_TABLE[(n >> 18) as usize & 63] as char);
		out.push(BASE64_TABLE[(n >> 12) as usize & 63] as char);
		out.push(if chunk.len() > 1 {
			BASE64_TABLE[(n >> 6) as usize & 63] as char
		} else {
			'='
		});
		out.push(if chunk.len() > 2 {
			BASE64_TABLE[n as usize & 63] as char
		} else {
			'='
		});
	}
	out
}

pub fn sha256_hex(data: &[u8]) -> String {
	match hash(MessageDigest::sha256(), data) {
		Ok(digest) => digest.iter().map(|b| format!("{:02x}", b)).collect(),
		Err(_) => String::new(),
	}
}

//---------- Ed25519 ----------
pub fn ed25519_generate() -> Option<([u8; 32], [u8; 32])> {
	let pkey = PKey::generate_ed25519().ok()?;
	let private = pkey.raw_private_key().ok()?;
	let public = pkey.raw_public_key().ok()?;
	if private.len() != 32 || public.len() != 32 {
		return None;
	}
	let mut seed = [0u8; 32];
	let mut public_key = [0u8; 32];
	seed.copy_from_slice(&private);
	public_key.copy_from_slice(&public);
	Some((seed, public_key))
}

pub fn ed25519_sign(seed: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
	let pkey = PKey::private_key_from_raw_bytes(seed, openssl::pkey::Id::ED25519).ok()?;
	let mut signer = Signer::new_without_digest(&pkey).ok()?;
	signer.sign_oneshot_to_vec(data).ok()
}

//---------- TOKEN/FINGERPRINT ----------
#[cfg(target_os = "linux")]
pub fn tpm_device() -> Option<String> {
	if let Ok(value) = std::env::var("RUMICHAT_TPM_DEVICE") {
		if value == "none" {
			return None;
		}
		return Some(value);
	}
	for path in ["/dev/tpmrm0", "/dev/tpm0"] {
		if std::path::Path::new(path).exists() {
			return Some(path.to_string());
		}
	}
	None
}

#[cfg(not(target_os = "linux"))]
pub fn tpm_device() -> Option<String> {
	//Windows/macOS向けのTPM封印は未対応。平文保存の警告を出して続行する
	None
}

fn write_private(path: &PathBuf, data: &[u8]) -> bool {
	let mut options = std::fs::OpenOptions::new();
	options.write(true).create(true).truncate(true);
	//既存ファイルが緩い権限でも、書き込む前に0600へ寄せる
	#[cfg(unix)]
	{
		use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
		options.mode(0o600);
		let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
	}
	//WindowsのACL設定は未対応。設定ディレクトリ配下へ置くのみ
	match options.open(path) {
		Ok(mut file) => file.write_all(data).is_ok(),
		Err(_) => false,
	}
}

fn run_tool(args: &[&str]) -> bool {
	std::process::Command::new(args[0])
		.args(&args[1..])
		.stdout(std::process::Stdio::null())
		.stderr(std::process::Stdio::null())
		.status()
		.map(|status| status.success())
		.unwrap_or(false)
}

fn tpm_seal(config: &Config, seed: &[u8; 32]) -> Option<Vec<u8>> {
	let dir = &config.config_dir;
	let primary = dir.join("tpm_primary.ctx");
	let plain = dir.join("tpm_plain.tmp");
	let public = dir.join("tpm_pub.tmp");
	let private = dir.join("tpm_priv.tmp");
	let cleanup = |config: &Config| {
		for name in ["tpm_plain.tmp", "tpm_pub.tmp", "tpm_priv.tmp"] {
			let _ = std::fs::remove_file(config.config_dir.join(name));
		}
	};
	if primary.exists() == false
		&& run_tool(&["tpm2_createprimary", "-C", "o", "-c", &primary.to_string_lossy()]) == false
	{
		return None;
	}
	if write_private(&plain, seed) == false {
		return None;
	}
	let ok = run_tool(&[
		"tpm2_create",
		"-C",
		&primary.to_string_lossy(),
		"-i",
		&plain.to_string_lossy(),
		"-u",
		&public.to_string_lossy(),
		"-r",
		&private.to_string_lossy(),
	]);
	if ok == false {
		cleanup(config);
		return None;
	}
	let public_data = std::fs::read(&public).ok()?;
	let private_data = std::fs::read(&private).ok()?;
	cleanup(config);
	let mut out = Vec::new();
	out.extend_from_slice(b"TPM1");
	out.extend_from_slice(&(public_data.len() as u32).to_be_bytes());
	out.extend_from_slice(&public_data);
	out.extend_from_slice(&private_data);
	Some(out)
}

fn tpm_unseal(config: &Config, data: &[u8]) -> Option<[u8; 32]> {
	if data.len() < 8 {
		return None;
	}
	let public_len = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
	if data.len() < 8 + public_len {
		return None;
	}
	let dir = &config.config_dir;
	let primary = dir.join("tpm_primary.ctx");
	let public = dir.join("tpm_pub.tmp");
	let private = dir.join("tpm_priv.tmp");
	let loaded = dir.join("tpm_loaded.ctx");
	let plain = dir.join("tpm_plain.tmp");
	write_private(&public, &data[8..8 + public_len]);
	write_private(&private, &data[8 + public_len..]);
	let ok = run_tool(&[
		"tpm2_load",
		"-C",
		&primary.to_string_lossy(),
		"-u",
		&public.to_string_lossy(),
		"-r",
		&private.to_string_lossy(),
		"-c",
		&loaded.to_string_lossy(),
	]) && run_tool(&[
		"tpm2_unseal",
		"-c",
		&loaded.to_string_lossy(),
		"-o",
		&plain.to_string_lossy(),
	]);
	let result = if ok {
		std::fs::read(&plain).ok().and_then(|seed| {
			if seed.len() == 32 {
				let mut out = [0u8; 32];
				out.copy_from_slice(&seed);
				Some(out)
			} else {
				None
			}
		})
	} else {
		None
	};
	for name in ["tpm_plain.tmp", "tpm_pub.tmp", "tpm_priv.tmp", "tpm_loaded.ctx"] {
		let _ = std::fs::remove_file(dir.join(name));
	}
	result
}

pub fn token_save(db: &crate::db::Db, config: &Config, seed: &[u8; 32]) -> bool {
	if tpm_device().is_some() {
		if let Some(sealed) = tpm_seal(config, seed) {
			return db.token_set(&sealed);
		}
		eprintln!("TPM封印に失敗したので平文で保存します");
	}
	db.token_set(seed)
}

pub fn token_load(db: &crate::db::Db, config: &Config) -> Option<[u8; 32]> {
	//旧TOKENファイルからは移行して消す
	let data = match db.token_get() {
		Some(data) => data,
		None => {
			let data = std::fs::read(config.config_dir.join("TOKEN")).ok()?;
			if db.token_set(&data) {
				let _ = std::fs::remove_file(config.config_dir.join("TOKEN"));
			}
			data
		}
	};
	if data.starts_with(b"TPM1") {
		return tpm_unseal(config, &data);
	}
	if data.len() == 32 {
		let mut seed = [0u8; 32];
		seed.copy_from_slice(&data);
		return Some(seed);
	}
	None
}

//---------- HTTP ----------
pub struct HttpResponse {
	pub status: i32,
	pub body: Vec<u8>,
	pub location: Option<String>,
}

pub enum StreamKind {
	Plain(TcpStream),
	Tls(Box<SslStream<TcpStream>>),
}

impl Read for StreamKind {
	fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
		match self {
			StreamKind::Plain(stream) => stream.read(buf),
			StreamKind::Tls(stream) => stream.read(buf),
		}
	}
}

impl Write for StreamKind {
	fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
		match self {
			StreamKind::Plain(stream) => stream.write(buf),
			StreamKind::Tls(stream) => stream.write(buf),
		}
	}
	fn flush(&mut self) -> std::io::Result<()> {
		match self {
			StreamKind::Plain(stream) => stream.flush(),
			StreamKind::Tls(stream) => stream.flush(),
		}
	}
}

fn bundled_ca_file() -> Option<PathBuf> {
	let exe = std::env::current_exe().ok()?;
	let dir = exe.parent()?;
	[
		dir.join("share")
			.join("ssl")
			.join("certs")
			.join("ca-certificates.crt"),
		dir.join("ca-certificates.crt"),
		//macOSの.app形式で配置された場合
		dir.join("..")
			.join("Resources")
			.join("share")
			.join("ssl")
			.join("certs")
			.join("ca-certificates.crt"),
	]
	.into_iter()
	.find(|path| path.is_file())
}

fn connect(host: &str, port: u16, tls: bool, timeout_sec: u64) -> Option<StreamKind> {
	let tcp = TcpStream::connect((host, port)).ok()?;
	let _ = tcp.set_read_timeout(Some(Duration::from_secs(timeout_sec)));
	let _ = tcp.set_write_timeout(Some(Duration::from_secs(timeout_sec)));
	if tls == false {
		return Some(StreamKind::Plain(tcp));
	}
	let mut builder = SslConnector::builder(SslMethod::tls_client()).ok()?;
	builder.set_verify(SslVerifyMode::PEER);
	//同梱版ではOpenSSLの既定CA探索先(Homebrew/MSYS2のprefix)が
	//実行環境に無いことがあるため、成果物同梱のCAも追加で読む
	if let Some(ca_file) = bundled_ca_file() {
		let _ = builder.set_ca_file(ca_file);
	}
	let connector = builder.build();
	let stream = connector.connect(host, tcp).ok()?;
	Some(StreamKind::Tls(Box::new(stream)))
}

//base_urlはscheme://host[:port]想定。パスは別引数
pub fn http_request(
	base_url: &str,
	method: &str,
	path: &str,
	body: Option<&[u8]>,
	extra_header_list: &[String],
) -> Option<HttpResponse> {
	http_request_typed(base_url, method, path, body, extra_header_list, "application/rsdf", 10)
}

//Acceptを指定する版(絵文字サーバーはRSDFだとシステムエラーになるためXMLで取る)
pub fn http_request_accept(
	base_url: &str,
	method: &str,
	path: &str,
	accept: &str,
) -> Option<HttpResponse> {
	http_request_limited(base_url, method, path, None, &[], "application/rsdf", 30, None, accept)
}

//Content-Typeとタイムアウトを指定する版(ファイルの分割アップロード用)
pub fn http_request_typed(
	base_url: &str,
	method: &str,
	path: &str,
	body: Option<&[u8]>,
	extra_header_list: &[String],
	content_type: &str,
	timeout_sec: u64,
) -> Option<HttpResponse> {
	http_request_limited(
		base_url,
		method,
		path,
		body,
		extra_header_list,
		content_type,
		timeout_sec,
		None,
		"application/rsdf",
	)
}

//max_body_lenを指定すると、応答本文がその長さに達した時点で読み取りを止めて
//切り詰めた本文を返す(先頭だけ欲しい場合用)
#[allow(clippy::too_many_arguments)]
fn http_request_limited(
	base_url: &str,
	method: &str,
	path: &str,
	body: Option<&[u8]>,
	extra_header_list: &[String],
	content_type: &str,
	timeout_sec: u64,
	max_body_len: Option<usize>,
	accept: &str,
) -> Option<HttpResponse> {
	let (tls, rest) = if let Some(rest) = base_url.strip_prefix("https://") {
		(true, rest)
	} else {
		(false, base_url.strip_prefix("http://")?)
	};
	let authority = rest.split('/').next().unwrap_or("");
	let default_port = if tls { 443 } else { 80 };
	//IPv6リテラル([::1]:443等)でも壊れないよう分ける
	let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
		match rest.split_once(']') {
			Some((host, port_part)) => (
				host,
				port_part
					.strip_prefix(':')
					.and_then(|port_text| port_text.parse().ok())
					.unwrap_or(default_port),
			),
			None => (authority, default_port),
		}
	} else {
		match authority.rsplit_once(':') {
			Some((host, port_text)) => (host, port_text.parse().unwrap_or(default_port)),
			None => (authority, default_port),
		}
	};
	let mut stream = connect(host, port, tls, timeout_sec)?;
	let mut request = format!(
		"{} {} HTTP/1.1\r\nHost: {}\r\nAccept: {}\r\nConnection: close\r\n",
		method, path, authority, accept
	);
	if let Some(body) = body {
		request.push_str(&format!(
			"Content-Length: {}\r\nContent-Type: {}\r\n",
			body.len(),
			content_type
		));
	}
	for header in extra_header_list {
		request.push_str(header);
		request.push_str("\r\n");
	}
	request.push_str("\r\n");
	stream.write_all(request.as_bytes()).ok()?;
	if let Some(body) = body {
		stream.write_all(body).ok()?;
	}
	let mut raw = Vec::new();
	let mut buf = [0u8; 16384];
	loop {
		match stream.read(&mut buf) {
			Ok(0) => break,
			Ok(count) => {
				raw.extend_from_slice(&buf[..count]);
				if let Some(max_body_len) = max_body_len {
					//ヘッダー分を見込んで少し余分に読んだら止める
					if raw.len() > max_body_len + 8192 {
						break;
					}
				} else if raw.len() > 16 * 1024 * 1024 {
					return None;
				}
			}
			Err(_) => break,
		}
	}
	let split = find_subslice(&raw, b"\r\n\r\n")?;
	let header_text = String::from_utf8_lossy(&raw[..split]).to_string();
	let mut body_data = raw[split + 4..].to_vec();
	let status = header_text
		.lines()
		.next()
		.and_then(|line| line.split_whitespace().nth(1))
		.and_then(|text| text.parse().ok())
		.unwrap_or(0);
	let mut location = None;
	let mut chunked = false;
	for line in header_text.lines().skip(1) {
		if let Some((name, value)) = line.split_once(':') {
			let name = name.trim().to_lowercase();
			let value = value.trim();
			if name == "location" {
				location = Some(value.to_string());
			}
			if name == "transfer-encoding" && value.to_lowercase().contains("chunked") {
				chunked = true;
			}
		}
	}
	if chunked {
		body_data = decode_chunked(&body_data);
	}
	if let Some(max_body_len) = max_body_len {
		body_data.truncate(max_body_len);
	}
	Some(HttpResponse {
		status,
		body: body_data,
		location,
	})
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
	haystack
		.windows(needle.len())
		.position(|window| window == needle)
}

fn decode_chunked(data: &[u8]) -> Vec<u8> {
	let mut out = Vec::new();
	let mut pos = 0;
	while pos < data.len() {
		let line_end = match find_subslice(&data[pos..], b"\r\n") {
			Some(offset) => pos + offset,
			None => break,
		};
		let size_text = String::from_utf8_lossy(&data[pos..line_end]).to_string();
		let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
			.unwrap_or(0);
		if size == 0 {
			break;
		}
		let start = line_end + 2;
		let end = std::cmp::min(start + size, data.len());
		out.extend_from_slice(&data[start..end]);
		pos = end + 2;
	}
	out
}

//任意URLのGET(アイコン画像用。リダイレクト5回まで)
pub fn http_get_url(url: &str) -> Option<Vec<u8>> {
	let mut current = url.to_string();
	for _ in 0..6 {
		let (base, path) = split_url(&current)?;
		let response = http_request(&base, "GET", &path, None, &[])?;
		if [301, 302, 303, 307, 308].contains(&response.status) {
			match response.location {
				Some(location) if location.starts_with("http") => current = location,
				Some(location) if location.starts_with('/') => {
					current = format!("{}{}", base, location)
				}
				_ => return None,
			}
			continue;
		}
		if response.status == 200 {
			return Some(response.body);
		}
		return None;
	}
	None
}

//任意URLの先頭max_lenバイトだけGETする(バイナリプレビュー用)。
//Rangeで要求し、無視されても読み取りを打ち切る
pub fn http_get_url_head(url: &str, max_len: usize) -> Option<Vec<u8>> {
	let mut current = url.to_string();
	for _ in 0..6 {
		let (base, path) = split_url(&current)?;
		let header_list = vec![format!("Range: bytes=0-{}", max_len.saturating_sub(1))];
		let response = http_request_limited(
			&base,
			"GET",
			&path,
			None,
			&header_list,
			"application/rsdf",
			10,
			Some(max_len),
			"application/rsdf",
		)?;
		if [301, 302, 303, 307, 308].contains(&response.status) {
			match response.location {
				Some(location) if location.starts_with("http") => current = location,
				Some(location) if location.starts_with('/') => {
					current = format!("{}{}", base, location)
				}
				_ => return None,
			}
			continue;
		}
		if response.status == 200 || response.status == 206 {
			return Some(response.body);
		}
		return None;
	}
	None
}

//任意URLをファイルへストリーミングダウンロードする(サイズ上限なし)。
//動画ビュワー・保存・既定アプリ用。progressは(受信済み, 合計)
pub fn http_download_url_to_file(
	url: &str,
	path: &std::path::Path,
	progress: &dyn Fn(u64, Option<u64>),
) -> bool {
	http_download_url_to_file_limited(url, path, progress, None)
}

//サイズ上限付き版。上限を超えるファイルは途中で打ち切って失敗にする
//(動画サムネ取得のために巨大な動画全体を落とさないため)
pub fn http_download_url_to_file_limited(
	url: &str,
	path: &std::path::Path,
	progress: &dyn Fn(u64, Option<u64>),
	max_len: Option<u64>,
) -> bool {
	let mut current = url.to_string();
	for _ in 0..6 {
		let (base, request_path) = match split_url(&current) {
			Some(pair) => pair,
			None => return false,
		};
		match download_once(&base, &request_path, path, progress, max_len) {
			DownloadResult::Done => return true,
			DownloadResult::Redirect(location) => {
				if location.starts_with("http") {
					current = location;
				} else if location.starts_with('/') {
					current = format!("{}{}", base, location);
				} else {
					return false;
				}
			}
			DownloadResult::Failed => return false,
		}
	}
	false
}

enum DownloadResult {
	Done,
	Redirect(String),
	Failed,
}

fn download_once(
	base_url: &str,
	path: &str,
	file_path: &std::path::Path,
	progress: &dyn Fn(u64, Option<u64>),
	max_len: Option<u64>,
) -> DownloadResult {
	let (tls, rest) = if let Some(rest) = base_url.strip_prefix("https://") {
		(true, rest)
	} else if let Some(rest) = base_url.strip_prefix("http://") {
		(false, rest)
	} else {
		return DownloadResult::Failed;
	};
	let authority = rest.split('/').next().unwrap_or("");
	let default_port = if tls { 443 } else { 80 };
	let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
		match rest.split_once(']') {
			Some((host, port_part)) => (
				host,
				port_part
					.strip_prefix(':')
					.and_then(|port_text| port_text.parse().ok())
					.unwrap_or(default_port),
			),
			None => (authority, default_port),
		}
	} else {
		match authority.rsplit_once(':') {
			Some((host, port_text)) => (host, port_text.parse().unwrap_or(default_port)),
			None => (authority, default_port),
		}
	};
	let mut stream = match connect(host, port, tls, 30) {
		Some(stream) => stream,
		None => return DownloadResult::Failed,
	};
	let request = format!(
		"GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
		path, authority
	);
	if stream.write_all(request.as_bytes()).is_err() {
		return DownloadResult::Failed;
	}
	//ヘッダーを読み切る
	let mut raw: Vec<u8> = Vec::new();
	let mut buf = [0u8; 16384];
	let header_end = loop {
		if let Some(split) = find_subslice(&raw, b"\r\n\r\n") {
			break split;
		}
		if raw.len() > 65536 {
			return DownloadResult::Failed;
		}
		match stream.read(&mut buf) {
			Ok(0) => return DownloadResult::Failed,
			Ok(count) => raw.extend_from_slice(&buf[..count]),
			Err(_) => return DownloadResult::Failed,
		}
	};
	let header_text = String::from_utf8_lossy(&raw[..header_end]).to_string();
	let status: u16 = header_text
		.lines()
		.next()
		.and_then(|line| line.split_whitespace().nth(1))
		.and_then(|text| text.parse().ok())
		.unwrap_or(0);
	let mut location = None;
	let mut chunked = false;
	let mut content_length: Option<u64> = None;
	for line in header_text.lines().skip(1) {
		if let Some((name, value)) = line.split_once(':') {
			let name = name.trim().to_lowercase();
			let value = value.trim();
			match name.as_str() {
				"location" => location = Some(value.to_string()),
				"transfer-encoding" => {
					if value.to_lowercase().contains("chunked") {
						chunked = true;
					}
				}
				"content-length" => content_length = value.parse().ok(),
				_ => {}
			}
		}
	}
	if [301, 302, 303, 307, 308].contains(&status) {
		return match location {
			Some(location) => DownloadResult::Redirect(location),
			None => DownloadResult::Failed,
		};
	}
	if status != 200 {
		return DownloadResult::Failed;
	}
	if let (Some(total), Some(max_len)) = (content_length, max_len) {
		if total > max_len {
			return DownloadResult::Failed;
		}
	}
	let mut file = match std::fs::File::create(file_path) {
		Ok(file) => file,
		Err(_) => return DownloadResult::Failed,
	};
	let mut received: u64 = 0;
	let mut pending: Vec<u8> = raw[header_end + 4..].to_vec();
	//chunkedの状態: 残りチャンク長(Noneはサイズ行待ち)
	let mut chunk_remaining: Option<usize> = None;
	loop {
		if pending.is_empty() {
			match stream.read(&mut buf) {
				Ok(0) => break,
				Ok(count) => pending.extend_from_slice(&buf[..count]),
				Err(_) => break,
			}
			continue;
		}
		if chunked {
			match chunk_remaining {
				None => {
					let line_end = match find_subslice(&pending, b"\r\n") {
						Some(offset) => offset,
						None => {
							//サイズ行が途中で切れている。続きを読む
							match stream.read(&mut buf) {
								Ok(0) => break,
								Ok(count) => pending.extend_from_slice(&buf[..count]),
								Err(_) => break,
							}
							continue;
						}
					};
					let size_text =
						String::from_utf8_lossy(&pending[..line_end]).to_string();
					let size = usize::from_str_radix(
						size_text.split(';').next().unwrap_or("").trim(),
						16,
					)
					.unwrap_or(0);
					pending.drain(..line_end + 2);
					if size == 0 {
						break;
					}
					chunk_remaining = Some(size);
				}
				Some(remaining) => {
					let take = remaining.min(pending.len());
					if file.write_all(&pending[..take]).is_err() {
						return DownloadResult::Failed;
					}
					received += take as u64;
					if let Some(max_len) = max_len {
						if received > max_len {
							return DownloadResult::Failed;
						}
					}
					progress(received, content_length);
					pending.drain(..take);
					if take == remaining {
						//チャンク末尾のCRLFを読み飛ばす
						while pending.len() < 2 {
							match stream.read(&mut buf) {
								Ok(0) => break,
								Ok(count) => pending.extend_from_slice(&buf[..count]),
								Err(_) => break,
							}
						}
						if pending.len() >= 2 {
							pending.drain(..2);
						}
						chunk_remaining = None;
					} else {
						chunk_remaining = Some(remaining - take);
					}
				}
			}
		} else {
			if file.write_all(&pending).is_err() {
				return DownloadResult::Failed;
			}
			received += pending.len() as u64;
			if let Some(max_len) = max_len {
				if received > max_len {
					return DownloadResult::Failed;
				}
			}
			progress(received, content_length);
			pending.clear();
			if let Some(total) = content_length {
				if received >= total {
					break;
				}
			}
		}
	}
	if file.flush().is_err() {
		return DownloadResult::Failed;
	}
	match content_length {
		Some(total) if received < total => DownloadResult::Failed,
		_ => DownloadResult::Done,
	}
}

fn split_url(url: &str) -> Option<(String, String)> {
	let scheme_end = url.find("://")? + 3;
	let path_start = url[scheme_end..].find('/').map(|offset| scheme_end + offset);
	match path_start {
		Some(index) => Some((url[..index].to_string(), url[index..].to_string())),
		None => Some((url.to_string(), "/".to_string())),
	}
}

pub fn uri_escape(text: &str) -> String {
	let mut out = String::new();
	for byte in text.bytes() {
		match byte {
			b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
				out.push(byte as char)
			}
			_ => out.push_str(&format!("%{:02X}", byte)),
		}
	}
	out
}

fn error_detail(response: &HttpResponse) -> String {
	if let Ok(root) = rsdf::decode(&response.body) {
		if let Some(error) = root.get("ERROR") {
			let code = error.get("CODE").and_then(|v| v.as_str()).unwrap_or("");
			let message = error.get("MESSAGE").and_then(|v| v.as_str()).unwrap_or("");
			let trace = error.get("TRACE").and_then(|v| v.as_str()).unwrap_or("");
			return format!("HTTP {} {}\n{}\n{}", response.status, code, message, trace);
		}
	}
	let text: String = response
		.body
		.iter()
		.take(1024)
		.map(|&byte| {
			if byte == b'\n' || byte == b'\t' || byte >= 0x20 {
				byte as char
			} else {
				'.'
			}
		})
		.collect();
	format!("HTTP {}\n{}", response.status, text)
}

//---------- 認証情報と署名付きAPI ----------
#[derive(Clone)]
pub struct Auth {
	pub seed: [u8; 32],
	pub fingerprint: String,
}

pub fn signed_api(
	auth: &Auth,
	base_url: &str,
	method: &str,
	path: &str,
	body: Option<Value>,
) -> Result<Value, String> {
	let body_bytes = match &body {
		Some(value) => Some(rsdf::encode(value)?),
		None => None,
	};
	signed_api_raw(auth, base_url, method, path, body_bytes.as_deref(), "application/rsdf", 10)
}

//生ボディで署名付きAPIを叩く版(ファイルの分割アップロード用。
//署名対象はRSDF版と同じで、ボディのSHA-256が入る)
pub fn signed_api_raw(
	auth: &Auth,
	base_url: &str,
	method: &str,
	path: &str,
	body_bytes: Option<&[u8]>,
	content_type: &str,
	timeout_sec: u64,
) -> Result<Value, String> {
	let timestamp = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map(|d| d.as_secs())
		.unwrap_or(0)
		.to_string();
	let nonce_bytes = random_bytes(8);
	let mut nonce_value = u64::from_le_bytes([
		nonce_bytes[0],
		nonce_bytes[1],
		nonce_bytes[2],
		nonce_bytes[3],
		nonce_bytes[4],
		nonce_bytes[5],
		nonce_bytes[6],
		nonce_bytes[7],
	]) & 0x7fff_ffff_ffff_ffff;
	if nonce_value == 0 {
		nonce_value = 1;
	}
	let nonce = nonce_value.to_string();
	let body_hash = sha256_hex(body_bytes.unwrap_or(&[]));
	//署名対象:pathはクエリ込み
	let sign_target = format!(
		"{}\n{}\n{}\n{}\n{}\n{}",
		method, timestamp, nonce, auth.fingerprint, path, body_hash
	);
	let signature = ed25519_sign(&auth.seed, sign_target.as_bytes())
		.ok_or_else(|| "署名に失敗しました".to_string())?;
	let header_list = vec![
		format!("Signature: {}", base64_encode(&signature)),
		format!("Signature-Key-ID: {}", auth.fingerprint),
		format!("Signature-Timestamp: {}", timestamp),
		format!("Signature-Nonce: {}", nonce),
	];
	let response = http_request_typed(base_url, method, path, body_bytes, &header_list, content_type, timeout_sec)
		.ok_or_else(|| format!("HTTP通信自体が失敗しました ({} {}{})", method, base_url, path))?;
	if response.status != 200 {
		return Err(error_detail(&response));
	}
	let root = rsdf::decode(&response.body)
		.map_err(|_| error_detail(&response))?;
	if let Some(status) = root.get("STATUS") {
		if status.as_bool() == Some(false) {
			return Err(error_detail(&response));
		}
	}
	Ok(root)
}

pub fn unsigned_api(
	base_url: &str,
	method: &str,
	path: &str,
	body: Option<Value>,
) -> Result<Value, String> {
	let body_bytes = match &body {
		Some(value) => Some(rsdf::encode(value)?),
		None => None,
	};
	let response = http_request(base_url, method, path, body_bytes.as_deref(), &[])
		.ok_or_else(|| format!("HTTP通信自体が失敗しました ({} {}{})", method, base_url, path))?;
	if response.status != 200 {
		return Err(error_detail(&response));
	}
	rsdf::decode(&response.body).map_err(|_| error_detail(&response))
}

pub fn dict_of(entry_list: Vec<(&str, Value)>) -> Value {
	Value::Dict(
		entry_list
			.into_iter()
			.map(|(key, value)| (key.to_string(), value))
			.collect(),
	)
}

//---------- RuAuth ----------
fn open_browser(url: &str) {
	if let Some(browser) = env_nonempty_os("RUMICHAT_BROWSER_CMD") {
		let _ = std::process::Command::new(browser).arg(url).spawn();
		return;
	}
	#[cfg(windows)]
	{
		let _ = std::process::Command::new("rundll32")
			.args(["url.dll,FileProtocolHandler", url])
			.spawn();
	}
	#[cfg(target_os = "macos")]
	{
		//macOSにはxdg-openが無い
		let _ = std::process::Command::new("open").arg(url).spawn();
	}
	#[cfg(not(any(windows, target_os = "macos")))]
	{
		let _ = std::process::Command::new("xdg-open").arg(url).spawn();
	}
}

pub fn ruauth(config: &Config) -> Result<([u8; 32], String), String> {
	let id_bytes = random_bytes(24);
	let auth_id: String = base64_encode(&id_bytes)
		.replace('+', "-")
		.replace('/', "_")
		.trim_end_matches('=')
		.to_string();
	let permission = uri_escape("account.data:read+write,chat.full:read+write");
	let name = uri_escape("るみチャット");
	let url = format!(
		"{}/auth.html?id={}&permission={}&name={}",
		config.account_url, auth_id, permission, name
	);
	open_browser(&url);
	let mut approved = false;
	for _ in 0..300 {
		std::thread::sleep(Duration::from_secs(2));
		if let Ok(root) = unsigned_api(
			&config.account_url,
			"GET",
			&format!("/api/auth/{}", auth_id),
			None,
		) {
			match root.get("STATE").and_then(|v| v.as_str()) {
				Some("APPROVED") => {
					approved = true;
					break;
				}
				Some("DENIED") => return Err("認証が拒否されました".to_string()),
				_ => {}
			}
		}
	}
	if approved == false {
		return Err("認証が時間切れになりました".to_string());
	}
	let (seed, public_key) = ed25519_generate().ok_or("鍵生成に失敗しました")?;
	let root = unsigned_api(
		&config.account_url,
		"POST",
		&format!("/api/auth/{}/login", auth_id),
		Some(dict_of(vec![(
			"PUBLICKEY",
			Value::String(base64_encode(&public_key)),
		)])),
	)?;
	let fingerprint = root
		.get("FINGERPRINT")
		.and_then(|v| v.as_str())
		.ok_or("FINGERPRINTが返ってきませんでした")?
		.to_string();
	Ok((seed, fingerprint))
}

//---------- ストリーミング ----------
#[derive(Clone, Debug)]
pub enum StreamMessage {
	Event(Value),
	Reconnected,
	AuthDenied,
}

fn stream_send(stream: &mut StreamKind, value: &Value) -> bool {
	let body = match rsdf::encode(value) {
		Ok(body) => body,
		Err(_) => return false,
	};
	let mut frame = Vec::new();
	frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
	frame.extend_from_slice(&body);
	stream.write_all(&frame).is_ok() && stream.flush().is_ok()
}

fn stream_recv(stream: &mut StreamKind) -> Option<Value> {
	let mut length_buf = [0u8; 4];
	stream.read_exact(&mut length_buf).ok()?;
	let length = u32::from_be_bytes(length_buf) as usize;
	if length == 0 || length > 16 * 1024 * 1024 {
		return None;
	}
	let mut body = vec![0u8; length];
	stream.read_exact(&mut body).ok()?;
	rsdf::decode(&body).ok()
}

enum AuthResult {
	Ok,
	Denied,
	Failed,
}

fn stream_authenticate(
	config: &Config,
	auth: &Auth,
) -> (Option<StreamKind>, AuthResult) {
	let mut stream = match connect(&config.stream_host, config.stream_port, config.stream_tls, 10) {
		Some(stream) => stream,
		None => return (None, AuthResult::Failed),
	};
	//READY\nを読む
	let mut line = Vec::new();
	loop {
		let mut byte = [0u8; 1];
		if stream.read_exact(&mut byte).is_err() {
			return (None, AuthResult::Failed);
		}
		line.push(byte[0]);
		if byte[0] == b'\n' || line.len() > 63 {
			break;
		}
	}
	if line != b"READY\n" {
		return (None, AuthResult::Failed);
	}
	if stream.write_all(b"COMPRESS=NONE\nTYPE=RSDF\n\n").is_err() {
		return (None, AuthResult::Failed);
	}
	let challenge_frame = match stream_recv(&mut stream) {
		Some(frame) => frame,
		None => return (None, AuthResult::Failed),
	};
	let challenge = match challenge_frame.get("CHALLENGE").and_then(|v| v.as_binary()) {
		Some(challenge) => challenge.to_vec(),
		None => return (None, AuthResult::Failed),
	};
	let signature = match ed25519_sign(&auth.seed, &challenge) {
		Some(signature) => signature,
		None => return (None, AuthResult::Failed),
	};
	let auth_frame = dict_of(vec![
		("TYPE", Value::String("AUTH".to_string())),
		("SIGN", Value::Binary(signature)),
		("FINGERPRINT", Value::String(auth.fingerprint.clone())),
	]);
	if stream_send(&mut stream, &auth_frame) == false {
		return (None, AuthResult::Failed);
	}
	match stream_recv(&mut stream) {
		Some(result) => {
			if result.get("STATUS").and_then(|v| v.as_bool()) == Some(true) {
				(Some(stream), AuthResult::Ok)
			} else {
				(None, AuthResult::Denied)
			}
		}
		None => (None, AuthResult::Failed),
	}
}

//初回接続。成功したらそのままセッションを回すスレッドへ渡す
pub fn stream_first_connect(config: &Config, auth: &Auth) -> Result<StreamKind, String> {
	let (stream, result) = stream_authenticate(config, auth);
	match result {
		AuthResult::Ok => Ok(stream.unwrap()),
		AuthResult::Denied => Err("ストリーミング認証が拒否されました".to_string()),
		AuthResult::Failed => Err("ストリーミング接続に失敗しました".to_string()),
	}
}

fn set_read_timeout(stream: &mut StreamKind, sec: u64) {
	match stream {
		StreamKind::Plain(tcp) => {
			let _ = tcp.set_read_timeout(Some(Duration::from_secs(sec)));
		}
		StreamKind::Tls(ssl) => {
			let _ = ssl
				.get_ref()
				.set_read_timeout(Some(Duration::from_secs(sec)));
		}
	}
}

//セッションを回し、切れたら再接続する。初回接続済みストリームを受け取る
pub fn stream_thread(
	config: Config,
	auth: Auth,
	first_stream: StreamKind,
	sender: Sender<StreamMessage>,
) {
	let mut stream = first_stream;
	let mut wait_sec = 3u64;
	loop {
		let session_start = SystemTime::now();
		set_read_timeout(&mut stream, 30);
		let mut silent_window = 0;
		'session: loop {
			let ping = dict_of(vec![("TYPE", Value::String("PING".to_string()))]);
			if stream_send(&mut stream, &ping) == false {
				break 'session;
			}
			//次のPINGまでフレームを読む。何か届けば生存
			let mut received = false;
			while let Some(frame) = stream_recv(&mut stream) {
				received = true;
				if frame.get("TYPE").and_then(|v| v.as_str()) == Some("EVENT") {
					let _ = sender.send(StreamMessage::Event(frame));
				}
			}
			if received {
				silent_window = 0;
			} else {
				silent_window += 1;
				if silent_window >= 2 {
					break 'session;
				}
			}
		}
		//再接続
		if session_start.elapsed().map(|d| d.as_secs()).unwrap_or(0) >= 60 {
			wait_sec = 3;
		}
		loop {
			std::thread::sleep(Duration::from_secs(wait_sec));
			let (new_stream, result) = stream_authenticate(&config, &auth);
			match result {
				AuthResult::Ok => {
					stream = new_stream.unwrap();
					let _ = sender.send(StreamMessage::Reconnected);
					break;
				}
				AuthResult::Denied => {
					let _ = sender.send(StreamMessage::AuthDenied);
					return;
				}
				AuthResult::Failed => {
					wait_sec = std::cmp::min(wait_sec * 2, 60);
				}
			}
		}
	}
}

//---------- 添付ファイルの分割アップロード ----------
//1ファイルの上限(サーバー側と合わせる)
pub const MAX_FILE_SIZE: u64 = 1024 * 1024 * 1024;
//添付数の上限(サーバー側と合わせる)
pub const MAX_ATTACH_COUNT: usize = 128;
//分割アップロードの初期チャンクサイズ。署名のタイムスタンプ許容が
//±10秒しかないため、転送に10秒以上かかる回線では401になる。
//その場合はチャンクを半分にして同じ位置から再送する
const UPLOAD_CHUNK_SIZE: usize = 8 * 1024 * 1024;
const UPLOAD_CHUNK_MIN: usize = 256 * 1024;

//拡張子からMIMEタイプを推定する。分からなければoctet-stream
pub fn guess_mimetype(path: &std::path::Path) -> String {
	let extension = path
		.extension()
		.map(|value| value.to_string_lossy().to_lowercase())
		.unwrap_or_default();
	let mimetype = match extension.as_str() {
		"png" => "image/png",
		"jpg" | "jpeg" => "image/jpeg",
		"gif" => "image/gif",
		"webp" => "image/webp",
		"avif" => "image/avif",
		"jxl" => "image/jxl",
		"bmp" => "image/bmp",
		"svg" => "image/svg+xml",
		"ico" => "image/x-icon",
		"tif" | "tiff" => "image/tiff",
		"mp4" => "video/mp4",
		"webm" => "video/webm",
		"mkv" => "video/x-matroska",
		"mov" => "video/quicktime",
		"avi" => "video/x-msvideo",
		"mp3" => "audio/mpeg",
		"ogg" => "audio/ogg",
		"opus" => "audio/opus",
		"flac" => "audio/flac",
		"wav" => "audio/wav",
		"m4a" => "audio/mp4",
		"pdf" => "application/pdf",
		"zip" => "application/zip",
		"gz" => "application/gzip",
		"xz" => "application/x-xz",
		"zst" => "application/zstd",
		"7z" => "application/x-7z-compressed",
		"tar" => "application/x-tar",
		"txt" | "log" => "text/plain",
		"md" => "text/markdown",
		"html" | "htm" => "text/html",
		"css" => "text/css",
		"js" => "text/javascript",
		"json" => "application/json",
		"xml" => "application/xml",
		"csv" => "text/csv",
		_ => "application/octet-stream",
	};
	mimetype.to_string()
}

//ファイル一覧を分割アップロードしてアップロードIDを返す。
//progressは(送信済みバイト数, 合計バイト数)で呼ばれる
pub fn upload_file_list(
	auth: &Auth,
	base_url: &str,
	path_list: &[std::path::PathBuf],
	progress: &dyn Fn(u64, u64),
) -> Result<i64, String> {
	use std::io::{Read, Seek, SeekFrom};

	if path_list.is_empty() {
		return Err("アップロードするファイルがありません".to_string());
	}
	if path_list.len() > MAX_ATTACH_COUNT {
		return Err(format!("添付できるのは{}個までです", MAX_ATTACH_COUNT));
	}

	let mut size_list: Vec<u64> = Vec::new();
	let mut total_size: u64 = 0;
	for path in path_list {
		let metadata = std::fs::metadata(path)
			.map_err(|error| format!("{} を読めません: {}", path.display(), error))?;
		if metadata.is_file() == false {
			return Err(format!("{} はファイルではありません", path.display()));
		}
		if metadata.len() > MAX_FILE_SIZE {
			return Err(format!("{} は1GiBを超えています", path.display()));
		}
		size_list.push(metadata.len());
		total_size += metadata.len();
	}

	let init = signed_api(
		auth,
		base_url,
		"POST",
		"/api/file/upload",
		Some(dict_of(vec![("COUNT", Value::I64(path_list.len() as i64))])),
	)?;
	let upload_id = init
		.get("UPLOAD_ID")
		.and_then(|value| value.as_i64())
		.ok_or_else(|| "アップロードIDが返ってきませんでした".to_string())?;

	let mut sent_size: u64 = 0;
	let mut chunk_size = UPLOAD_CHUNK_SIZE;
	for (number, path) in path_list.iter().enumerate() {
		let size = size_list[number];
		let mimetype = guess_mimetype(path);
		let mut file = std::fs::File::open(path)
			.map_err(|error| format!("{} を開けません: {}", path.display(), error))?;
		let mut offset: u64 = 0;
		//0バイトのファイルも1回だけ空チャンクを送って完了させる
		loop {
			let want = std::cmp::min(chunk_size as u64, size - offset) as usize;
			let mut buffer = vec![0u8; want];
			file.seek(SeekFrom::Start(offset))
				.map_err(|error| format!("{} を読めません: {}", path.display(), error))?;
			file.read_exact(&mut buffer)
				.map_err(|error| format!("{} を読めません: {}", path.display(), error))?;

			let request_path = format!(
				"/api/file/upload/{}/{}?SIZE={}&MIMETYPE={}&OFFSET={}",
				upload_id,
				number,
				size,
				uri_escape(&mimetype),
				offset
			);
			//転送が長引くと署名のタイムスタンプがずれて401になる。
			//経路のNGINX等のボディ上限に当たると413になる。
			//どちらもサーバー側に届いていないので、チャンクを
			//半分にして同じ位置から再送する
			let result = signed_api_raw(
				auth,
				base_url,
				"POST",
				&request_path,
				Some(&buffer),
				&mimetype,
				120,
			);
			let response = match result {
				Ok(response) => response,
				Err(detail) => {
					let shrinkable = detail.starts_with("HTTP 401")
						|| detail.starts_with("HTTP 413");
					if shrinkable && want > UPLOAD_CHUNK_MIN {
						//実際に送った量より確実に小さくする
						chunk_size = std::cmp::max(
							std::cmp::min(chunk_size / 2, want / 2),
							UPLOAD_CHUNK_MIN,
						);
						continue;
					}
					return Err(detail);
				}
			};

			let received = response
				.get("RECEIVED")
				.and_then(|value| value.as_i64())
				.unwrap_or(0) as u64;
			if received != offset + want as u64 {
				return Err(format!(
					"アップロードの受信量が合いません ({}: 期待{} 実際{})",
					path.display(),
					offset + want as u64,
					received
				));
			}
			offset = received;
			progress(sent_size + offset, total_size);
			if offset >= size {
				break;
			}
		}
		sent_size += size;
	}

	Ok(upload_id)
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::io::{Read, Write};
	use std::net::TcpListener;

	#[test]
	fn mimetype_guess() {
		assert_eq!(guess_mimetype(std::path::Path::new("a.PNG")), "image/png");
		assert_eq!(guess_mimetype(std::path::Path::new("a.zip")), "application/zip");
		assert_eq!(
			guess_mimetype(std::path::Path::new("a.unknown")),
			"application/octet-stream"
		);
		assert_eq!(
			guess_mimetype(std::path::Path::new("noext")),
			"application/octet-stream"
		);
	}

	//リダイレクト+chunkedのストリーミングダウンロード
	#[test]
	fn download_to_file_chunked() {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let port = listener.local_addr().unwrap().port();
		let server = std::thread::spawn(move || {
			//1回目: リダイレクト
			let (mut stream, _) = listener.accept().unwrap();
			let mut buf = [0u8; 4096];
			let _ = stream.read(&mut buf);
			let _ = stream.write_all(
				b"HTTP/1.1 302 Found\r\nLocation: /file.bin\r\nContent-Length: 0\r\n\r\n",
			);
			//2回目: chunkedで本文
			let (mut stream, _) = listener.accept().unwrap();
			let _ = stream.read(&mut buf);
			let body = vec![0xABu8; 100000];
			let mut response =
				b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
			for chunk in body.chunks(30000) {
				response.extend_from_slice(format!("{:X}\r\n", chunk.len()).as_bytes());
				response.extend_from_slice(chunk);
				response.extend_from_slice(b"\r\n");
			}
			response.extend_from_slice(b"0\r\n\r\n");
			let _ = stream.write_all(&response);
		});
		let path = std::env::temp_dir().join(format!(
			"rumichat-download-test-{}.bin",
			std::process::id()
		));
		let progress = std::cell::Cell::new(0u64);
		let ok = http_download_url_to_file(
			&format!("http://127.0.0.1:{}/old", port),
			&path,
			&|received, _| progress.set(received),
		);
		server.join().unwrap();
		assert!(ok);
		assert_eq!(progress.get(), 100000);
		let data = std::fs::read(&path).unwrap();
		let _ = std::fs::remove_file(&path);
		assert_eq!(data.len(), 100000);
		assert!(data.iter().all(|byte| *byte == 0xAB));
	}

	//サイズ上限を超えるファイルはダウンロードを失敗にする
	#[test]
	fn download_to_file_limited() {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let port = listener.local_addr().unwrap().port();
		let server = std::thread::spawn(move || {
			let (mut stream, _) = listener.accept().unwrap();
			let mut buf = [0u8; 4096];
			let _ = stream.read(&mut buf);
			let _ = stream.write_all(
				b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\n",
			);
			let _ = stream.write_all(&vec![0xCDu8; 100000]);
		});
		let path = std::env::temp_dir().join(format!(
			"rumichat-download-limited-test-{}.bin",
			std::process::id()
		));
		let ok = http_download_url_to_file_limited(
			&format!("http://127.0.0.1:{}/file.bin", port),
			&path,
			&|_, _| {},
			Some(1000),
		);
		server.join().unwrap();
		let _ = std::fs::remove_file(&path);
		assert!(ok == false);
	}

	//モックサーバー相手に初期化→分割アップロード→完了まで通す
	#[test]
	fn upload_round_trip() {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let port = listener.local_addr().unwrap().port();
		let server = std::thread::spawn(move || {
			let mut request_list: Vec<(String, Vec<u8>)> = Vec::new();
			//初期化1回+ファイル2件分(通常1件は1チャンク、0バイト1件)
			for _ in 0..3 {
				let (mut stream, _) = listener.accept().unwrap();
				let mut raw = Vec::new();
				let mut buf = [0u8; 8192];
				let header_end;
				loop {
					let count = stream.read(&mut buf).unwrap();
					raw.extend_from_slice(&buf[..count]);
					if let Some(pos) = find_subslice(&raw, b"\r\n\r\n") {
						header_end = pos + 4;
						break;
					}
				}
				let header_text = String::from_utf8_lossy(&raw[..header_end]).to_string();
				let content_length: usize = header_text
					.lines()
					.find_map(|line| {
						line.to_lowercase()
							.strip_prefix("content-length:")
							.map(|value| value.trim().parse().unwrap())
					})
					.unwrap_or(0);
				while raw.len() < header_end + content_length {
					let count = stream.read(&mut buf).unwrap();
					if count == 0 {
						break;
					}
					raw.extend_from_slice(&buf[..count]);
				}
				let path = header_text
					.lines()
					.next()
					.unwrap()
					.split_whitespace()
					.nth(1)
					.unwrap()
					.to_string();
				let body = raw[header_end..header_end + content_length].to_vec();
				let response_body = if path == "/api/file/upload" {
					rsdf::encode(&dict_of(vec![
						("STATUS", Value::Bool(true)),
						("UPLOAD_ID", Value::I64(42)),
					]))
					.unwrap()
				} else {
					//OFFSET+ボディ長を受信量として返す
					let offset: i64 = path
						.split("OFFSET=")
						.nth(1)
						.unwrap()
						.parse()
						.unwrap();
					rsdf::encode(&dict_of(vec![
						("STATUS", Value::Bool(true)),
						("RECEIVED", Value::I64(offset + body.len() as i64)),
						("COMPLETE", Value::Bool(true)),
					]))
					.unwrap()
				};
				let response = format!(
					"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
					response_body.len()
				);
				stream.write_all(response.as_bytes()).unwrap();
				stream.write_all(&response_body).unwrap();
				request_list.push((path, body));
			}
			request_list
		});

		let dir = std::env::temp_dir().join(format!("rumichat-upload-test-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let file1 = dir.join("hello.txt");
		std::fs::write(&file1, b"hello world").unwrap();
		let file2 = dir.join("empty.bin");
		std::fs::write(&file2, b"").unwrap();

		let auth = Auth {
			seed: [7u8; 32],
			fingerprint: "test".to_string(),
		};
		let progress_list = std::cell::RefCell::new(Vec::new());
		let upload_id = upload_file_list(
			&auth,
			&format!("http://127.0.0.1:{}", port),
			&[file1, file2],
			&|sent, total| progress_list.borrow_mut().push((sent, total)),
		)
		.unwrap();
		assert_eq!(upload_id, 42);

		let request_list = server.join().unwrap();
		assert_eq!(request_list[0].0, "/api/file/upload");
		assert_eq!(
			request_list[1].0,
			"/api/file/upload/42/0?SIZE=11&MIMETYPE=text%2Fplain&OFFSET=0"
		);
		assert_eq!(request_list[1].1, b"hello world");
		assert_eq!(
			request_list[2].0,
			"/api/file/upload/42/1?SIZE=0&MIMETYPE=application%2Foctet-stream&OFFSET=0"
		);
		assert_eq!(request_list[2].1.len(), 0);
		assert_eq!(progress_list.borrow().last(), Some(&(11, 11)));
		let _ = std::fs::remove_dir_all(&dir);
	}

	//経路のボディ上限(413)に当たったらチャンクを縮めて再送する
	#[test]
	fn upload_shrinks_on_413() {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let port = listener.local_addr().unwrap().port();
		let server = std::thread::spawn(move || {
			let mut received: Vec<u8> = Vec::new();
			let mut chunk_count = 0;
			loop {
				let (mut stream, _) = listener.accept().unwrap();
				let mut raw = Vec::new();
				let mut buf = [0u8; 65536];
				let header_end;
				loop {
					let count = stream.read(&mut buf).unwrap();
					raw.extend_from_slice(&buf[..count]);
					if let Some(pos) = find_subslice(&raw, b"\r\n\r\n") {
						header_end = pos + 4;
						break;
					}
				}
				let header_text = String::from_utf8_lossy(&raw[..header_end]).to_string();
				let content_length: usize = header_text
					.lines()
					.find_map(|line| {
						line.to_lowercase()
							.strip_prefix("content-length:")
							.map(|value| value.trim().parse().unwrap())
					})
					.unwrap_or(0);
				while raw.len() < header_end + content_length {
					let count = stream.read(&mut buf).unwrap();
					if count == 0 {
						break;
					}
					raw.extend_from_slice(&buf[..count]);
				}
				let path = header_text
					.lines()
					.next()
					.unwrap()
					.split_whitespace()
					.nth(1)
					.unwrap()
					.to_string();
				let body = raw[header_end..header_end + content_length].to_vec();
				if path == "/api/file/upload" {
					let response_body = rsdf::encode(&dict_of(vec![
						("STATUS", Value::Bool(true)),
						("UPLOAD_ID", Value::I64(43)),
					]))
					.unwrap();
					let response = format!(
						"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
						response_body.len()
					);
					stream.write_all(response.as_bytes()).unwrap();
					stream.write_all(&response_body).unwrap();
					continue;
				}
				//300000バイトを超えるチャンクは413で弾く(NGINXの上限の真似)
				if body.len() > 300_000 {
					let response = "HTTP/1.1 413 Request Entity Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
					stream.write_all(response.as_bytes()).unwrap();
					continue;
				}
				chunk_count += 1;
				received.extend_from_slice(&body);
				let offset: i64 = path.split("OFFSET=").nth(1).unwrap().parse().unwrap();
				let complete = offset + body.len() as i64 >= 1024 * 1024;
				let response_body = rsdf::encode(&dict_of(vec![
					("STATUS", Value::Bool(true)),
					("RECEIVED", Value::I64(offset + body.len() as i64)),
					("COMPLETE", Value::Bool(complete)),
				]))
				.unwrap();
				let response = format!(
					"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
					response_body.len()
				);
				stream.write_all(response.as_bytes()).unwrap();
				stream.write_all(&response_body).unwrap();
				if complete {
					break;
				}
			}
			(received, chunk_count)
		});

		let dir = std::env::temp_dir().join(format!("rumichat-upload-413-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let file = dir.join("big.bin");
		let data: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
		std::fs::write(&file, &data).unwrap();

		let auth = Auth {
			seed: [7u8; 32],
			fingerprint: "test".to_string(),
		};
		let upload_id = upload_file_list(
			&auth,
			&format!("http://127.0.0.1:{}", port),
			&[file],
			&|_, _| {},
		)
		.unwrap();
		assert_eq!(upload_id, 43);
		let (received, chunk_count) = server.join().unwrap();
		assert_eq!(received, data);
		assert!(chunk_count > 1);
		let _ = std::fs::remove_dir_all(&dir);
	}
}
