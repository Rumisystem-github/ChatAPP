//メンション変換
//入力欄では@UIDと書き、送信時に<@ユーザー内部ID>へ置換する。
//表示時は対応が分かる分だけ<@内部ID>を@UIDへ戻す
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

//UIDに使える文字(英数字と_-.)
fn is_uid_char(c: char) -> bool {
	c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'
}

//@の直前がこの文字ならメンションとして扱わない
//(メールアドレス、URLパス、@@uid、既に<@数字>形式のもの)
fn is_blocked_prev(c: char) -> bool {
	is_uid_char(c) || c == '/' || c == '@' || c == '<'
}

//本文中の@UID候補を、出現順・重複なしで取り出す
//文末の.はUIDに含めない
pub fn candidate_uid_list(text: &str) -> Vec<String> {
	let char_list: Vec<char> = text.chars().collect();
	let mut uid_list: Vec<String> = Vec::new();
	let mut pos = 0;
	while pos < char_list.len() {
		if char_list[pos] != '@' {
			pos += 1;
			continue;
		}
		if pos > 0 && is_blocked_prev(char_list[pos - 1]) {
			pos += 1;
			continue;
		}
		let mut end = pos + 1;
		while end < char_list.len() && is_uid_char(char_list[end]) {
			end += 1;
		}
		//末尾の.は文末の句読点として切り離す
		let mut uid_end = end;
		while uid_end > pos + 1 && char_list[uid_end - 1] == '.' {
			uid_end -= 1;
		}
		if uid_end > pos + 1 {
			let uid: String = char_list[pos + 1..uid_end].iter().collect();
			if uid_list.contains(&uid) == false {
				uid_list.push(uid);
			}
		}
		pos = if end > pos + 1 { end } else { pos + 1 };
	}
	uid_list
}

//@UIDを<@内部ID>へ置換する。対応表に無いUIDはそのまま残す
pub fn replace_for_send(text: &str, uid_id_map: &HashMap<String, i64>) -> String {
	if uid_id_map.is_empty() {
		return text.to_string();
	}
	let char_list: Vec<char> = text.chars().collect();
	let mut result = String::new();
	let mut pos = 0;
	while pos < char_list.len() {
		if char_list[pos] != '@' || (pos > 0 && is_blocked_prev(char_list[pos - 1])) {
			result.push(char_list[pos]);
			pos += 1;
			continue;
		}
		let mut end = pos + 1;
		while end < char_list.len() && is_uid_char(char_list[end]) {
			end += 1;
		}
		let mut uid_end = end;
		while uid_end > pos + 1 && char_list[uid_end - 1] == '.' {
			uid_end -= 1;
		}
		let mut replaced = false;
		if uid_end > pos + 1 {
			let uid: String = char_list[pos + 1..uid_end].iter().collect();
			if let Some(user_id) = uid_id_map.get(&uid) {
				result.push_str(&format!("<@{}>", user_id));
				//切り離した末尾の.はそのまま出す
				for i in uid_end..end {
					result.push(char_list[i]);
				}
				replaced = true;
			}
		}
		if replaced == false {
			for i in pos..end.max(pos + 1) {
				result.push(char_list[i]);
			}
		}
		pos = if end > pos + 1 { end } else { pos + 1 };
	}
	result
}

//本文中の<@内部ID>のID一覧を、出現順・重複なしで取り出す
pub fn mention_id_list(text: &str) -> Vec<i64> {
	let char_list: Vec<char> = text.chars().collect();
	let mut id_list: Vec<i64> = Vec::new();
	let mut pos = 0;
	while pos + 2 < char_list.len() {
		if char_list[pos] == '<' && char_list[pos + 1] == '@' {
			let mut end = pos + 2;
			while end < char_list.len() && char_list[end].is_ascii_digit() {
				end += 1;
			}
			if end > pos + 2 && end < char_list.len() && char_list[end] == '>' {
				let id_text: String = char_list[pos + 2..end].iter().collect();
				if let Ok(user_id) = id_text.parse::<i64>() {
					if id_list.contains(&user_id) == false {
						id_list.push(user_id);
					}
				}
				pos = end + 1;
				continue;
			}
		}
		pos += 1;
	}
	id_list
}

//本文が指定ユーザーをメンションしているか(<@内部ID>形式)。
//本文を複製せずバイト列のまま走査する。先頭の0は数値として寄せる
pub fn is_mentioned(text: &str, user_id: i64) -> bool {
	let byte_list = text.as_bytes();
	let mut pos = 0;
	while pos + 2 < byte_list.len() {
		if byte_list[pos] == b'<' && byte_list[pos + 1] == b'@' {
			let mut end = pos + 2;
			let mut value: i64 = 0;
			let mut overflow = false;
			while end < byte_list.len() && byte_list[end].is_ascii_digit() {
				let digit = (byte_list[end] - b'0') as i64;
				match value.checked_mul(10) {
					Some(next) => match next.checked_add(digit) {
						Some(next) => value = next,
						None => overflow = true,
					},
					None => overflow = true,
				}
				end += 1;
			}
			if end > pos + 2 && end < byte_list.len() && byte_list[end] == b'>' {
				if overflow == false && value == user_id {
					return true;
				}
				pos = end + 1;
				continue;
			}
		}
		pos += 1;
	}
	false
}

//<@内部ID>を@UIDへ戻す。対応表に無いIDはそのまま残す
pub fn replace_for_display(text: &str, id_uid_map: &HashMap<i64, String>) -> String {
	if id_uid_map.is_empty() {
		return text.to_string();
	}
	let char_list: Vec<char> = text.chars().collect();
	let mut result = String::new();
	let mut pos = 0;
	while pos < char_list.len() {
		let mut replaced = false;
		if char_list[pos] == '<' && pos + 2 < char_list.len() && char_list[pos + 1] == '@' {
			let mut end = pos + 2;
			while end < char_list.len() && char_list[end].is_ascii_digit() {
				end += 1;
			}
			if end > pos + 2 && end < char_list.len() && char_list[end] == '>' {
				let id_text: String = char_list[pos + 2..end].iter().collect();
				if let Ok(user_id) = id_text.parse::<i64>() {
					if let Some(uid) = id_uid_map.get(&user_id) {
						result.push('@');
						result.push_str(uid);
						pos = end + 1;
						replaced = true;
					}
				}
			}
		}
		if replaced == false {
			result.push(char_list[pos]);
			pos += 1;
		}
	}
	result
}

//---------- 表示用の対応表(プロフィール取得で分かった分) ----------

fn display_map() -> &'static RwLock<HashMap<i64, String>> {
	static MAP: OnceLock<RwLock<HashMap<i64, String>>> = OnceLock::new();
	MAP.get_or_init(|| RwLock::new(HashMap::new()))
}

//内部IDとUIDの対応を覚える(表示変換用)
pub fn register_display_uid(user_id: i64, uid: &str) {
	if let Ok(mut map) = display_map().write() {
		map.insert(user_id, uid.to_string());
	}
}

//表示用に<@内部ID>を@UIDへ戻す(分かる分だけ)
pub fn display_text(text: &str) -> String {
	if text.contains("<@") == false {
		return text.to_string();
	}
	match display_map().read() {
		Ok(map) => replace_for_display(text, &map),
		Err(_) => text.to_string(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn send_map() -> HashMap<String, i64> {
		let mut map = HashMap::new();
		map.insert("rumisan".to_string(), 100);
		map.insert("ai-chan_1.5".to_string(), 200);
		map
	}

	#[test]
	fn candidate_extraction() {
		assert_eq!(
			candidate_uid_list("@rumisan こんにちは @ai-chan_1.5."),
			vec!["rumisan".to_string(), "ai-chan_1.5".to_string()]
		);
		//重複は1件に寄せる
		assert_eq!(
			candidate_uid_list("@rumisan @rumisan"),
			vec!["rumisan".to_string()]
		);
		//メールアドレス・URLパス・@@・<@数字>は拾わない
		assert!(candidate_uid_list("mail@example.com").is_empty());
		assert!(candidate_uid_list("https://example.com/@rumisan").is_empty());
		assert!(candidate_uid_list("@@rumisan").is_empty());
		assert!(candidate_uid_list("<@100>").is_empty());
		//@だけ・文末の.だけは拾わない
		assert!(candidate_uid_list("@ @.").is_empty());
	}

	#[test]
	fn replace_for_send_basic() {
		let map = send_map();
		assert_eq!(
			replace_for_send("@rumisan 見て", &map),
			"<@100> 見て"
		);
		//文末の.は残す
		assert_eq!(
			replace_for_send("hello @ai-chan_1.5.", &map),
			"hello <@200>."
		);
		//対応表に無いUIDはそのまま
		assert_eq!(
			replace_for_send("@unknown_user 見て", &map),
			"@unknown_user 見て"
		);
		//既に<@数字>形式はそのまま
		assert_eq!(replace_for_send("<@100> 見て", &map), "<@100> 見て");
		//メールアドレスは置換しない
		assert_eq!(
			replace_for_send("rumisan@example.com", &map),
			"rumisan@example.com"
		);
	}

	#[test]
	fn display_roundtrip() {
		let mut map = HashMap::new();
		map.insert(100, "rumisan".to_string());
		assert_eq!(
			replace_for_display("<@100> と <@999>", &map),
			"@rumisan と <@999>"
		);
		assert_eq!(mention_id_list("<@100> <@999> <@100>"), vec![100, 999]);
		assert!(mention_id_list("<@abc> <@> <@12").is_empty());
	}

	#[test]
	fn is_mentioned_basic() {
		assert!(is_mentioned("<@100> 見て", 100));
		assert!(is_mentioned("ねえ <@999> と <@100>", 100));
		//先頭の0は数値として寄る
		assert!(is_mentioned("<@00100> 見て", 100));
		//別のID・前方一致では当たらない
		assert!(is_mentioned("<@1000> 見て", 100) == false);
		assert!(is_mentioned("<@10> 見て", 100) == false);
		assert!(is_mentioned("メンションなし", 100) == false);
		//壊れた形式は拾わない
		assert!(is_mentioned("<@100 見て", 100) == false);
		assert!(is_mentioned("<@ 100> 見て", 100) == false);
		assert!(is_mentioned("<@100 > 見て", 100) == false);
		assert!(is_mentioned("<@-100> 見て", 100) == false);
		assert!(is_mentioned("@rumisan 見て", 100) == false);
		//大きすぎる数字は無視して、後続の正常なメンションは拾う
		assert!(is_mentioned("<@99999999999999999999> <@100>", 100));
		assert!(is_mentioned("<@99999999999999999999>", 100) == false);
	}
}
