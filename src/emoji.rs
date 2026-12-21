//絵文字(emoji.rumiserver.jp)連携
//入力中のUnicode絵文字は:名前:へ、送信時に:名前:を:ID:へ変換し、
//表示時は:ID:をlookupして画像を本文へ入れる
use crate::net;
use gtk::{gdk_pixbuf, glib};
use crate::rsdf::Value;
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

pub const EMOJI_BASE_URL: &str = "https://emoji.rumiserver.jp";

#[derive(Debug, Clone)]
pub struct EmojiInfo {
	pub id: i64,
	pub name: String,
	pub url: String,
	pub mimetype: String,
}

fn value_i64(value: Option<&Value>) -> Option<i64> {
	match value {
		Some(Value::String(text)) => text.parse().ok(),
		other => other.and_then(|v| v.as_i64()),
	}
}

fn emoji_from_value(value: &Value) -> Option<EmojiInfo> {
	Some(EmojiInfo {
		id: value_i64(value.get("ID"))?,
		name: value.get("NAME")?.as_str()?.to_string(),
		url: value.get("URL")?.as_str()?.to_string(),
		mimetype: value
			.get("MIMETYPE")
			.and_then(|v| v.as_str())
			.unwrap_or("")
			.to_string(),
	})
}

//絵文字サーバーはRSDFリクエストでシステムエラー(0x5000)になるため、
//XMLで取得してValueの形へ変換する
fn api_get(path: &str) -> Option<Value> {
	let response =
		net::http_request_accept(EMOJI_BASE_URL, "GET", path, "application/xml")?;
	if response.status != 200 {
		return None;
	}
	let text = String::from_utf8_lossy(&response.body);
	let root = parse_xml(&text)?;
	if root.get("STATUS").and_then(|v| v.as_str()) == Some("true") {
		Some(root)
	} else {
		None
	}
}

fn xml_unescape(text: &str) -> String {
	let mut out = String::with_capacity(text.len());
	let mut rest = text;
	while let Some(index) = rest.find('&') {
		out.push_str(&rest[..index]);
		let tail = &rest[index..];
		let end = match tail.find(';') {
			Some(end) if end <= 10 => end,
			_ => {
				out.push('&');
				rest = &tail[1..];
				continue;
			}
		};
		let entity = &tail[1..end];
		match entity {
			"amp" => out.push('&'),
			"lt" => out.push('<'),
			"gt" => out.push('>'),
			"quot" => out.push('"'),
			"apos" => out.push('\''),
			_ => {
				if let Some(code) = entity
					.strip_prefix("#x")
					.and_then(|hex| u32::from_str_radix(hex, 16).ok())
					.or_else(|| {
						entity
							.strip_prefix('#')
							.and_then(|dec| dec.parse::<u32>().ok())
					}) {
					if let Some(c) = char::from_u32(code) {
						out.push(c);
					}
				} else {
					out.push_str(&tail[..=end]);
				}
			}
		}
		rest = &tail[end + 1..];
	}
	out.push_str(rest);
	out
}

//単純なXMLパーサ。子要素は辞書、繰り返し要素は配列、葉は文字列にする
fn parse_xml(text: &str) -> Option<Value> {
	fn parse_element(chars: &[char], pos: &mut usize) -> Option<(String, Value)> {
		//開始タグ
		if chars.get(*pos) != Some(&'<') {
			return None;
		}
		*pos += 1;
		let name_start = *pos;
		while *pos < chars.len() && chars[*pos] != '>' && chars[*pos] != '/' {
			*pos += 1;
		}
		let name: String = chars[name_start..*pos].iter().collect();
		let name = name
			.split_whitespace()
			.next()
			.unwrap_or("")
			.to_string();
		if chars.get(*pos) == Some(&'/') {
			//空要素
			*pos += 1;
			if chars.get(*pos) == Some(&'>') {
				*pos += 1;
			}
			return Some((name, Value::String(String::new())));
		}
		if chars.get(*pos) != Some(&'>') {
			return None;
		}
		*pos += 1;
		let mut child_list: Vec<(String, Value)> = Vec::new();
		let mut text_content = String::new();
		loop {
			if *pos >= chars.len() {
				return None;
			}
			if chars[*pos] == '<' {
				if chars.get(*pos + 1) == Some(&'/') {
					//終了タグ
					while *pos < chars.len() && chars[*pos] != '>' {
						*pos += 1;
					}
					*pos += 1;
					break;
				}
				let (child_name, child_value) = parse_element(chars, pos)?;
				child_list.push((child_name, child_value));
			} else {
				let start = *pos;
				while *pos < chars.len() && chars[*pos] != '<' {
					*pos += 1;
				}
				let chunk: String = chars[start..*pos].iter().collect();
				text_content.push_str(&xml_unescape(&chunk));
			}
		}
		if child_list.is_empty() {
			return Some((name, Value::String(text_content)));
		}
		//同名要素は配列へまとめる
		let mut dict: Vec<(String, Value)> = Vec::new();
		for (child_name, child_value) in child_list {
			if let Some(entry) = dict.iter_mut().find(|(key, _)| *key == child_name) {
				match &mut entry.1 {
					Value::Array(array) => array.push(child_value),
					other => {
						let first = std::mem::replace(other, Value::Null);
						*other = Value::Array(vec![first, child_value]);
					}
				}
			} else {
				dict.push((child_name, child_value));
			}
		}
		Some((name, Value::Dict(dict)))
	}
	let chars: Vec<char> = text.chars().collect();
	let mut pos = 0;
	//XML宣言等を読み飛ばす
	while pos < chars.len() && chars[pos] != '<' {
		pos += 1;
	}
	if chars.get(pos + 1) == Some(&'?') {
		while pos < chars.len() && chars[pos] != '>' {
			pos += 1;
		}
		pos += 1;
	}
	let (_, root) = parse_element(&chars, &mut pos)?;
	Some(root)
}

//子要素が1件だけだと配列にならないため、単体でも配列として取り出す
fn value_array(value: Option<&Value>) -> Vec<&Value> {
	match value {
		Some(Value::Array(array)) => array.iter().collect(),
		Some(single) => vec![single],
		None => Vec::new(),
	}
}

//名前から絵文字を引く(/api/lookup/emoji/{name})。無ければNone
pub fn lookup_by_name(name: &str) -> Option<EmojiInfo> {
	let path = format!("/api/lookup/emoji/{}", net::uri_escape(name));
	emoji_from_value(api_get(&path)?.get("EMOJI")?)
}

//IDから絵文字を引く(/api/emoji/{id})。無ければNone
pub fn lookup_by_id(id: i64) -> Option<EmojiInfo> {
	let path = format!("/api/emoji/{}", id);
	emoji_from_value(api_get(&path)?.get("EMOJI")?)
}

//カテゴリ一覧(ID, 名前)
pub fn category_list() -> Vec<(i64, String)> {
	let mut list = Vec::new();
	if let Some(root) = api_get("/api/category") {
		{
			let array = value_array(
				root.get("LIST").and_then(|v| v.get("CATEGORY")),
			);
			for item in array {
				if let (Some(id), Some(name)) = (
					value_i64(item.get("ID")),
					item.get("NAME").and_then(|v| v.as_str()),
				) {
					list.push((id, name.to_string()));
				}
			}
		}
	}
	list
}

//カテゴリ内の絵文字一覧(ページング無しで全件返る)
pub fn category_items(category_id: i64) -> Vec<EmojiInfo> {
	let mut list = Vec::new();
	let path = format!("/api/category/{}", category_id);
	if let Some(root) = api_get(&path) {
		{
			let array = value_array(
				root.get("CATEGORY")
					.and_then(|v| v.get("ITEM"))
					.and_then(|v| v.get("EMOJI")),
			);
			for item in array {
				if let Some(info) = emoji_from_value(item) {
					list.push(info);
				}
			}
		}
	}
	list
}

//---------- 起動時取得とキャッシュ ----------

//起動時に毎回取得する絵文字データ一式
#[derive(Default)]
pub struct EmojiRegistry {
	pub category_list: Vec<(i64, String)>,
	pub item_map: HashMap<i64, Vec<EmojiInfo>>,
	by_id: HashMap<i64, EmojiInfo>,
	by_name: HashMap<String, i64>,
}

fn registry() -> &'static RwLock<Option<EmojiRegistry>> {
	static REGISTRY: OnceLock<RwLock<Option<EmojiRegistry>>> = OnceLock::new();
	REGISTRY.get_or_init(|| RwLock::new(None))
}

pub fn registry_loaded() -> bool {
	registry().read().map(|r| r.is_some()).unwrap_or(false)
}

pub fn registry_category_list() -> Vec<(i64, String)> {
	registry()
		.read()
		.ok()
		.and_then(|r| r.as_ref().map(|reg| reg.category_list.clone()))
		.unwrap_or_default()
}

pub fn registry_category_items(category_id: i64) -> Vec<EmojiInfo> {
	registry()
		.read()
		.ok()
		.and_then(|r| {
			r.as_ref()
				.and_then(|reg| reg.item_map.get(&category_id).cloned())
		})
		.unwrap_or_default()
}

pub fn registry_by_id(id: i64) -> Option<EmojiInfo> {
	registry()
		.read()
		.ok()
		.and_then(|r| r.as_ref().and_then(|reg| reg.by_id.get(&id).cloned()))
}

pub fn registry_id_by_name(name: &str) -> Option<i64> {
	registry()
		.read()
		.ok()
		.and_then(|r| r.as_ref().and_then(|reg| reg.by_name.get(name).copied()))
}

//絵文字画像のディスクキャッシュ置き場
pub fn image_cache_path(id: i64) -> std::path::PathBuf {
	net::cache_dir().join("emoji").join(id.to_string())
}

pub fn image_cache_read(id: i64) -> Option<Vec<u8>> {
	std::fs::read(image_cache_path(id)).ok()
}

pub fn image_cache_write(id: i64, data: &[u8]) {
	let path = image_cache_path(id);
	if let Some(dir) = path.parent() {
		let _ = std::fs::create_dir_all(dir);
	}
	let part_path = path.with_extension("part");
	if std::fs::write(&part_path, data).is_ok() {
		let _ = std::fs::rename(&part_path, &path);
	}
}

//表示用サムネイル(56px PNG、28px表示の2倍)のキャッシュ置き場。
//原本がSVG/WebP/APNGでも、表示時はPNGを読むだけにして
//ピッカーを開くときのデコード負荷とローダー不足を避ける
pub fn thumbnail_path(id: i64) -> std::path::PathBuf {
	net::cache_dir()
		.join("emoji")
		.join(format!("{}.thumb.png", id))
}

pub fn thumbnail_read(id: i64) -> Option<Vec<u8>> {
	std::fs::read(thumbnail_path(id)).ok()
}

fn thumbnail_write(id: i64, data: &[u8]) {
	let path = thumbnail_path(id);
	if let Some(dir) = path.parent() {
		let _ = std::fs::create_dir_all(dir);
	}
	let part_path = path.with_extension("png.part");
	if std::fs::write(&part_path, data).is_ok() {
		let _ = std::fs::rename(&part_path, &path);
	}
}

const THUMBNAIL_SIZE: i32 = 56;

//pixbufで読める形式なら縮小してPNG化する
fn pixbuf_thumbnail_png(data: &[u8]) -> Option<Vec<u8>> {
	use gdk_pixbuf::prelude::PixbufLoaderExt;
	let loader = gdk_pixbuf::PixbufLoader::new();
	loader.connect_size_prepared(|loader, width, height| {
		//高さ基準。横に大きい絵文字は横に大きいままにする
		//(横は高さの8倍まで)
		let ratio = f64::min(
			THUMBNAIL_SIZE as f64 / height as f64,
			(THUMBNAIL_SIZE * 8) as f64 / width as f64,
		);
		if (ratio - 1.0).abs() > f64::EPSILON {
			loader.set_size(
				((width as f64 * ratio) as i32).max(1),
				((height as f64 * ratio) as i32).max(1),
			);
		}
	});
	if loader.write(data).is_err() || loader.close().is_err() {
		return None;
	}
	loader.pixbuf()?.save_to_bufferv("png", &[]).ok()
}

//APNGはgdk-pixbufが読めないので、アニメーション用チャンクを
//落として静止PNG(先頭フレーム)にする
fn apng_to_png(data: &[u8]) -> Option<Vec<u8>> {
	if data.len() < 8 || &data[..8] != b"\x89PNG\r\n\x1a\n" {
		return None;
	}
	let mut out = data[..8].to_vec();
	let mut pos = 8usize;
	let mut is_apng = false;
	while pos + 8 <= data.len() {
		let length =
			u32::from_be_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
		let kind = &data[pos + 4..pos + 8];
		let end = pos + 8 + length + 4;
		if end > data.len() {
			return None;
		}
		if kind == b"acTL" {
			is_apng = true;
		}
		if kind != b"acTL" && kind != b"fcTL" && kind != b"fdAT" {
			out.extend_from_slice(&data[pos..end]);
		}
		pos = end;
	}
	if is_apng {
		Some(out)
	} else {
		None
	}
}

//SVGはresvgでラスタライズする(ローダー有無に依存しない)
fn svg_thumbnail_png(data: &[u8]) -> Option<Vec<u8>> {
	let tree = resvg::usvg::Tree::from_data(
		data,
		&resvg::usvg::Options::default(),
	)
	.ok()?;
	let size = tree.size();
	let scale = f64::min(
		THUMBNAIL_SIZE as f64 / size.height() as f64,
		(THUMBNAIL_SIZE * 8) as f64 / size.width() as f64,
	) as f32;
	let width = ((size.width() * scale).ceil() as u32).max(1);
	let height = ((size.height() * scale).ceil() as u32).max(1);
	let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
	resvg::render(
		&tree,
		resvg::tiny_skia::Transform::from_scale(scale, scale),
		&mut pixmap.as_mut(),
	);
	pixmap.encode_png().ok()
}

//WebPはimage-webpでデコードする
fn webp_thumbnail_png(data: &[u8]) -> Option<Vec<u8>> {
	let mut decoder =
		image_webp::WebPDecoder::new(std::io::Cursor::new(data)).ok()?;
	let (width, height) = decoder.dimensions();
	let mut buf = vec![0u8; decoder.output_buffer_size()?];
	decoder.read_image(&mut buf).ok()?;
	let has_alpha = decoder.has_alpha();
	let channels = if has_alpha { 4 } else { 3 };
	let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
		&glib::Bytes::from(&buf),
		gdk_pixbuf::Colorspace::Rgb,
		has_alpha,
		8,
		width as i32,
		height as i32,
		width as i32 * channels,
	);
	let ratio = f64::min(
		THUMBNAIL_SIZE as f64 / height as f64,
		(THUMBNAIL_SIZE * 8) as f64 / width as f64,
	);
	let scaled = if (ratio - 1.0).abs() > f64::EPSILON {
		pixbuf.scale_simple(
			((width as f64 * ratio) as i32).max(1),
			((height as f64 * ratio) as i32).max(1),
			gdk_pixbuf::InterpType::Bilinear,
		)?
	} else {
		pixbuf
	};
	scaled.save_to_bufferv("png", &[]).ok()
}

//原本からサムネイルPNGを作る。形式は中身で判別する
pub fn make_thumbnail_png(data: &[u8]) -> Option<Vec<u8>> {
	if let Some(png) = pixbuf_thumbnail_png(data) {
		return Some(png);
	}
	if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
		return webp_thumbnail_png(data);
	}
	if let Some(png) = apng_to_png(data) {
		return pixbuf_thumbnail_png(&png);
	}
	//SVG(XML宣言やコメントが前に付くことがある)
	let head = &data[..data.len().min(1024)];
	if head.windows(4).any(|window| window == b"<svg")
		|| head.windows(5).any(|window| window == b"<?xml")
	{
		return svg_thumbnail_png(data);
	}
	None
}

//サムネイルを用意する。既にあればそれを、無ければ原本から作る
pub fn ensure_thumbnail(id: i64, original: Option<&[u8]>) -> Option<Vec<u8>> {
	if let Some(png) = thumbnail_read(id) {
		return Some(png);
	}
	let owned;
	let data = match original {
		Some(data) => data,
		None => {
			owned = image_cache_read(id)?;
			&owned
		}
	};
	let png = make_thumbnail_png(data)?;
	thumbnail_write(id, &png);
	Some(png)
}

//GIF/APNGのアニメーションフレーム
pub struct AnimFrame {
	pub width: u32,
	pub height: u32,
	pub rgba: Vec<u8>,
	pub delay_ms: u32,
}

//原本がGIF/APNGなら全フレームをRGBAで返す(静止画はNone)
pub fn decode_animation(data: &[u8]) -> Option<Vec<AnimFrame>> {
	use image::AnimationDecoder;
	let frames: Vec<image::Frame> = if data.starts_with(b"GIF8") {
		image::codecs::gif::GifDecoder::new(std::io::Cursor::new(data))
			.ok()?
			.into_frames()
			.collect_frames()
			.ok()?
	} else if data.starts_with(b"\x89PNG")
		&& data.windows(4).any(|window| window == b"acTL")
	{
		let decoder =
			image::codecs::png::PngDecoder::new(std::io::Cursor::new(data))
				.ok()?;
		if decoder.is_apng().ok()? == false {
			return None;
		}
		decoder.apng().ok()?.into_frames().collect_frames().ok()?
	} else {
		return None;
	};
	if frames.len() < 2 {
		return None;
	}
	Some(
		frames
			.into_iter()
			.take(200)
			.map(|frame| {
				let (numer, denom) = frame.delay().numer_denom_ms();
				let delay_ms = numer.checked_div(denom).unwrap_or(100).max(20);
				let buffer = frame.into_buffer();
				AnimFrame {
					width: buffer.width(),
					height: buffer.height(),
					rgba: buffer.into_raw(),
					delay_ms,
				}
			})
			.collect(),
	)
}

//起動時タスク: 絵文字データを毎回取得し、画像は未キャッシュ分だけ取得する。
//progress(段階名, 完了数, 全体数)で進捗を通知する。失敗しても起動は止めない
pub fn startup_fetch<F>(mut progress: F)
where
	F: FnMut(&str, usize, usize),
{
	let category_list = category_list();
	if category_list.is_empty() {
		progress("絵文字データ取得失敗", 0, 0);
		return;
	}
	//カテゴリごとのアイテムを並列取得
	let total_category = category_list.len();
	let (sender, receiver) =
		std::sync::mpsc::channel::<(i64, Vec<EmojiInfo>)>();
	let queue = std::sync::Arc::new(std::sync::Mutex::new(
		category_list
			.iter()
			.map(|(id, _)| *id)
			.collect::<Vec<_>>(),
	));
	let mut worker_list = Vec::new();
	for _ in 0..8 {
		let queue = queue.clone();
		let sender = sender.clone();
		worker_list.push(std::thread::spawn(move || loop {
			let category_id = {
				let mut locked = queue.lock().unwrap();
				locked.pop()
			};
			match category_id {
				Some(category_id) => {
					let items = category_items(category_id);
					let _ = sender.send((category_id, items));
				}
				None => break,
			}
		}));
	}
	drop(sender);
	let mut item_map: HashMap<i64, Vec<EmojiInfo>> = HashMap::new();
	let mut done = 0;
	for (category_id, items) in receiver {
		item_map.insert(category_id, items);
		done += 1;
		progress("絵文字データ", done, total_category);
	}
	for worker in worker_list {
		let _ = worker.join();
	}
	let mut reg = EmojiRegistry {
		category_list,
		item_map,
		by_id: HashMap::new(),
		by_name: HashMap::new(),
	};
	for items in reg.item_map.values() {
		for item in items {
			reg.by_id.insert(item.id, item.clone());
			reg.by_name.insert(item.name.clone(), item.id);
		}
	}
	let all_items: Vec<EmojiInfo> = reg.by_id.values().cloned().collect();
	if let Ok(mut locked) = registry().write() {
		*locked = Some(reg);
	}
	//画像キャッシュ: サムネイル既にあるものは取得しない。
	//原本だけあるものは再取得せずサムネイルだけ作る
	let missing_list: Vec<EmojiInfo> = all_items
		.into_iter()
		.filter(|item| thumbnail_path(item.id).exists() == false)
		.collect();
	let total_image = missing_list.len();
	progress("絵文字画像", 0, total_image);
	if total_image == 0 {
		return;
	}
	let (sender, receiver) = std::sync::mpsc::channel::<()>();
	let queue = std::sync::Arc::new(std::sync::Mutex::new(missing_list));
	let mut worker_list = Vec::new();
	for _ in 0..16 {
		let queue = queue.clone();
		let sender = sender.clone();
		worker_list.push(std::thread::spawn(move || loop {
			let item = {
				let mut locked = queue.lock().unwrap();
				locked.pop()
			};
			match item {
				Some(item) => {
					let data = match image_cache_read(item.id) {
						Some(data) => Some(data),
						None => {
							let data = net::http_get_url(&item.url);
							if let Some(data) = &data {
								image_cache_write(item.id, data);
							}
							data
						}
					};
					if let Some(data) = data {
						let _ = ensure_thumbnail(item.id, Some(&data));
					}
					let _ = sender.send(());
				}
				None => break,
			}
		}));
	}
	drop(sender);
	let mut done = 0;
	for _ in receiver {
		done += 1;
		progress("絵文字画像", done, total_image);
	}
	for worker in worker_list {
		let _ = worker.join();
	}
}

//---------- Unicode絵文字→:名前: ----------

//コードポイント列(ハイフンつなぎ16進)→名前。EmojiBEのUnicodeシード由来
fn unicode_name_map() -> &'static HashMap<String, &'static str> {
	static MAP: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
	MAP.get_or_init(|| {
		let mut map = HashMap::new();
		for line in include_str!("../asset/emoji/unicode_names.tsv").lines() {
			if let Some((codepoints, name)) = line.split_once('\t') {
				if codepoints.starts_with('#') == false {
					map.insert(codepoints.to_string(), name);
				}
			}
		}
		map
	})
}

//絵文字シーケンスの最大コードポイント数(ZWJ連結の家族等)
const MAX_EMOJI_CODEPOINTS: usize = 10;

fn codepoints_key(chars: &[char]) -> String {
	chars
		.iter()
		.map(|c| format!("{:x}", *c as u32))
		.collect::<Vec<_>>()
		.join("-")
}

//位置posから始まるUnicode絵文字を探し、(名前, 消費文字数)を返す。
//異体字セレクタ(U+FE0F)付き・なしの両方を試す
fn match_unicode_emoji(chars: &[char], pos: usize) -> Option<(&'static str, usize)> {
	let map = unicode_name_map();
	let max_len = MAX_EMOJI_CODEPOINTS.min(chars.len() - pos);
	for len in (1..=max_len).rev() {
		let slice = &chars[pos..pos + len];
		if let Some(name) = map.get(&codepoints_key(slice)) {
			return Some((name, len));
		}
		//末尾のU+FE0Fを落とした形でも引く
		if slice[len - 1] == '\u{fe0f}' && len > 1 {
			if let Some(name) = map.get(&codepoints_key(&slice[..len - 1])) {
				return Some((name, len));
			}
		}
		//U+FE0Fを挟んだ形(例: 2764-fe0f-200d-...)の正規化は
		//シード側の表記に合わせて、FE0Fを全部落とした形も試す
		let stripped: Vec<char> = slice
			.iter()
			.copied()
			.filter(|c| *c != '\u{fe0f}')
			.collect();
		if stripped.len() != len {
			if let Some(name) = map.get(&codepoints_key(&stripped)) {
				return Some((name, len));
			}
		}
	}
	None
}

//Unicode絵文字を:名前:へ変換する。バックスラッシュ直後の絵文字はそのまま。
//対応表に無い絵文字(国旗・新しい絵文字等)もそのまま残す
pub fn convert_unicode_to_name(text: &str) -> String {
	let chars: Vec<char> = text.chars().collect();
	let mut out = String::with_capacity(text.len());
	let mut pos = 0;
	while pos < chars.len() {
		if chars[pos] == '\\' && pos + 1 < chars.len() {
			//エスケープされた絵文字は変換しない
			if let Some((_, len)) = match_unicode_emoji(&chars, pos + 1) {
				out.push('\\');
				out.extend(&chars[pos + 1..pos + 1 + len]);
				pos += 1 + len;
				continue;
			}
		}
		if let Some((name, len)) = match_unicode_emoji(&chars, pos) {
			out.push(':');
			out.push_str(name);
			out.push(':');
			pos += len;
			continue;
		}
		out.push(chars[pos]);
		pos += 1;
	}
	out
}

//---------- :名前:→:ID:(送信時) ----------

//:名前:の名前として許す文字。空白・コロン・改行は含めない
fn is_name_char(c: char) -> bool {
	c != ':' && c.is_whitespace() == false && c.is_control() == false
}

//text中の:名前:トークンを走査し、変換関数で置き換える。
//\:名前:はエスケープとしてそのまま残す
fn replace_name_tokens<F>(text: &str, mut replace: F) -> String
where
	F: FnMut(&str) -> Option<String>,
{
	let chars: Vec<char> = text.chars().collect();
	let mut out = String::with_capacity(text.len());
	let mut pos = 0;
	while pos < chars.len() {
		if chars[pos] == '\\' && pos + 1 < chars.len() && chars[pos + 1] == ':' {
			//エスケープ: 次のコロンまでそのまま出す
			let mut end = pos + 2;
			while end < chars.len() && is_name_char(chars[end]) {
				end += 1;
			}
			if end < chars.len() && chars[end] == ':' && end > pos + 2 {
				out.extend(&chars[pos..=end]);
				pos = end + 1;
				continue;
			}
		}
		if chars[pos] == ':' {
			let mut end = pos + 1;
			while end < chars.len() && is_name_char(chars[end]) {
				end += 1;
			}
			if end < chars.len() && chars[end] == ':' && end > pos + 1 {
				let name: String = chars[pos + 1..end].iter().collect();
				if let Some(replaced) = replace(&name) {
					out.push_str(&replaced);
					pos = end + 1;
					continue;
				}
			}
		}
		out.push(chars[pos]);
		pos += 1;
	}
	out
}

//送信時変換: Unicode絵文字→:名前:→lookupして:ID:。
//lookupで見つからない名前はそのまま残す。数字だけの名前は
//既にID形式なので触らない(編集時の再送信対策)
pub fn convert_for_send(text: &str) -> String {
	let converted = convert_unicode_to_name(text);
	let mut cache: HashMap<String, Option<i64>> = HashMap::new();
	replace_name_tokens(&converted, |name| {
		if name.chars().all(|c| c.is_ascii_digit()) {
			return None;
		}
		let id = cache.entry(name.to_string()).or_insert_with(|| {
			registry_id_by_name(name)
				.or_else(|| lookup_by_name(name).map(|info| info.id))
		});
		id.map(|id| format!(":{}:", id))
	})
}

//---------- 表示時の:ID:分解 ----------

#[derive(Debug, Clone, PartialEq)]
pub enum Segment {
	Text(String),
	Emoji(i64),
}

//本文をテキストと:ID:絵文字に分解する。\:ID:はそのままテキスト。
//数字でない:名前:はそのままテキストとして残す
pub fn split_display_segments(text: &str) -> Vec<Segment> {
	let mut list: Vec<Segment> = Vec::new();
	let mut current = String::new();
	let chars: Vec<char> = text.chars().collect();
	let mut pos = 0;
	while pos < chars.len() {
		if chars[pos] == ':' && (pos == 0 || chars[pos - 1] != '\\') {
			let mut end = pos + 1;
			while end < chars.len() && chars[end].is_ascii_digit() {
				end += 1;
			}
			if end < chars.len() && chars[end] == ':' && end > pos + 1 {
				let id_text: String = chars[pos + 1..end].iter().collect();
				if let Ok(id) = id_text.parse::<i64>() {
					if current.is_empty() == false {
						list.push(Segment::Text(std::mem::take(&mut current)));
					}
					list.push(Segment::Emoji(id));
					pos = end + 1;
					continue;
				}
			}
		}
		current.push(chars[pos]);
		pos += 1;
	}
	if current.is_empty() == false {
		list.push(Segment::Text(current));
	}
	list
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn xml_parse() {
		let root = parse_xml(
			"<RESULT><STATUS>true</STATUS><LIST><CATEGORY><ID>1</ID><NAME>a&amp;b</NAME></CATEGORY><CATEGORY><ID>2</ID><NAME>c</NAME></CATEGORY></LIST></RESULT>",
		)
		.unwrap();
		assert_eq!(root.get("STATUS").unwrap().as_str(), Some("true"));
		let list = value_array(root.get("LIST").unwrap().get("CATEGORY"));
		assert_eq!(list.len(), 2);
		assert_eq!(value_i64(list[0].get("ID")), Some(1));
		assert_eq!(list[0].get("NAME").unwrap().as_str(), Some("a&b"));
	}

	#[test]
	fn thumbnail_from_svg() {
		let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><circle cx="64" cy="64" r="60" fill="#ffcc00"/></svg>"##;
		let png = make_thumbnail_png(svg).expect("svg thumbnail");
		assert!(png.starts_with(b"\x89PNG"));
	}

	#[test]
	fn apng_chunks_stripped() {
		//acTLを含むPNGは静止PNGへ変換される
		let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
		for kind in [b"IHDR", b"acTL", b"fcTL", b"IDAT", b"fdAT", b"IEND"] {
			data.extend_from_slice(&0u32.to_be_bytes());
			data.extend_from_slice(kind);
			data.extend_from_slice(&0u32.to_be_bytes());
		}
		let png = apng_to_png(&data).expect("apng");
		assert!(png.windows(4).any(|w| w == b"IDAT"));
		assert!(png.windows(4).any(|w| w == b"acTL") == false);
		assert!(png.windows(4).any(|w| w == b"fdAT") == false);
	}

	#[test]
	#[ignore]
	fn live_decode_animation() {
		//キャッシュ済み原本からGIF/APNGがアニメーションとして読めるか
		let dir = net::cache_dir().join("emoji");
		let mut gif_count = 0;
		let mut apng_count = 0;
		for entry in std::fs::read_dir(dir).unwrap() {
			let path = entry.unwrap().path();
			if path.extension().is_some() {
				continue;
			}
			let data = std::fs::read(&path).unwrap();
			if data.starts_with(b"GIF8") {
				if decode_animation(&data).is_some() {
					gif_count += 1;
				} else {
					println!("gif not animated: {:?}", path);
				}
			} else if data.windows(4).any(|window| window == b"acTL") {
				if decode_animation(&data).is_some() {
					apng_count += 1;
				} else {
					println!("apng not animated: {:?}", path);
				}
			}
		}
		println!("gif {} apng {}", gif_count, apng_count);
		assert!(gif_count > 0 && apng_count > 0);
	}

	#[test]
	#[ignore]
	fn live_startup_fetch() {
		startup_fetch(|label, done, total| {
			if done % 500 == 0 || done == total {
				println!("{} {}/{}", label, done, total);
			}
		});
		assert!(registry_loaded());
		assert!(registry_by_id(1).is_some());
		assert_eq!(registry_id_by_name("grinning_face"), Some(1));
	}

	#[test]
	fn unicode_to_name() {
		assert_eq!(convert_unicode_to_name("a😀b"), "a:grinning_face:b");
		assert_eq!(convert_unicode_to_name("❤️"), ":red_heart:");
		assert_eq!(convert_unicode_to_name("👍🏽"), ":thumbs_up_medium_skin_tone:");
		//エスケープされた絵文字はそのまま
		assert_eq!(convert_unicode_to_name("\\😀"), "\\😀");
		//対応表に無いもの(国旗)はそのまま
		assert_eq!(convert_unicode_to_name("🇯🇵"), "🇯🇵");
		assert_eq!(convert_unicode_to_name("普通の文"), "普通の文");
	}

	#[test]
	fn name_token_replace() {
		let out = replace_name_tokens("x :foo: y \\:bar: :baz:", |name| {
			if name == "foo" {
				Some(":123:".to_string())
			} else {
				None
			}
		});
		assert_eq!(out, "x :123: y \\:bar: :baz:");
	}

	#[test]
	fn display_segments() {
		assert_eq!(
			split_display_segments("a:123:b\\:456::789:"),
			vec![
				Segment::Text("a".to_string()),
				Segment::Emoji(123),
				Segment::Text("b\\:456:".to_string()),
				Segment::Emoji(789),
			]
		);
		assert_eq!(
			split_display_segments(":名前:だけ"),
			vec![Segment::Text(":名前:だけ".to_string())]
		);
	}
}
