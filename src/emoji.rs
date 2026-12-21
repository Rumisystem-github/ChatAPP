//絵文字(emoji.rumiserver.jp)連携
//入力中のUnicode絵文字は:名前:へ、送信時に:名前:を:ID:へ変換し、
//表示時は:ID:をlookupして画像を本文へ入れる
use crate::net;
use crate::rsdf::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

pub const EMOJI_BASE_URL: &str = "https://emoji.rumiserver.jp";

#[derive(Debug, Clone)]
pub struct EmojiInfo {
	pub id: i64,
	pub name: String,
	pub url: String,
}

fn emoji_from_value(value: &Value) -> Option<EmojiInfo> {
	Some(EmojiInfo {
		id: value.get("ID")?.as_i64()?,
		name: value.get("NAME")?.as_str()?.to_string(),
		url: value.get("URL")?.as_str()?.to_string(),
	})
}

fn api_get(path: &str) -> Option<Value> {
	net::unsigned_api(EMOJI_BASE_URL, "GET", path, None).ok()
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
		if let Some(array) = root
			.get("LIST")
			.and_then(|v| v.get("CATEGORY"))
			.and_then(|v| v.as_array())
		{
			for item in array {
				if let (Some(id), Some(name)) = (
					item.get("ID").and_then(|v| v.as_i64()),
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
		if let Some(array) = root
			.get("CATEGORY")
			.and_then(|v| v.get("ITEM"))
			.and_then(|v| v.get("EMOJI"))
			.and_then(|v| v.as_array())
		{
			for item in array {
				if let Some(info) = emoji_from_value(item) {
					list.push(info);
				}
			}
		}
	}
	list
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
		let id = cache
			.entry(name.to_string())
			.or_insert_with(|| lookup_by_name(name).map(|info| info.id));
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
