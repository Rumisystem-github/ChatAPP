//るみチャットクライアント(Rust+GTK3)
//C版chat-client.cの移植。機能はREADME参照
//真偽値の否定は!ではなく==falseと書く作法のため、clippyのbool_comparisonだけ許可する
#![allow(clippy::bool_comparison)]
//Windowsでダブルクリック起動したときにコンソール窓を出さない
#![cfg_attr(windows, windows_subsystem = "windows")]
mod net;
mod rsdf;

use gtk::prelude::*;
use net::{Auth, Config, StreamMessage};
use rsdf::Value;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc::{channel, Sender};
use std::time::Duration;

type ApiResult = Result<Value, String>;

//履歴の1回分の取得件数(初期・過去読み込み共通)
const HISTORY_LIMIT: usize = 50;

enum Job {
	DmList(ApiResult),
	GroupList(ApiResult),
	RoomList(i64, ApiResult),
	GroupUserList(i64, u64, ApiResult),
	History(u64, i64, bool, ApiResult),
	MessageDetail(i64, ApiResult),
	Send(i64, ApiResult),
	Edit(i64, i64, String, String, ApiResult),
	Delete(ApiResult),
	DmOpen(ApiResult),
	GroupCreate(ApiResult),
	RoomCreate(i64, ApiResult),
	Join(ApiResult),
	JoinRequestList(i64, ApiResult),
	JoinDecision(ApiResult),
	Profile(i64, Option<String>, Option<Vec<u8>>),
}

#[derive(Clone)]
struct DmEntry {
	user_id: i64,
	room_id: i64,
}

#[derive(Clone)]
struct GroupEntry {
	id: i64,
	owner_id: i64,
	name: String,
	accepted: bool,
}

#[derive(Clone)]
struct RoomEntry {
	id: i64,
	name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GroupUserEntry {
	user_id: i64,
	is_online: bool,
}

struct MessageRow {
	message_id: i64,
	user_id: i64,
	text: String,
	create_at: String,
	row: gtk::ListBoxRow,
	separator: gtk::Label,
	date_text: String,
	head: gtk::Label,
	body: gtk::Label,
	icon: gtk::Image,
	dummy_token: i64,
	edit_pending: bool,
}

struct Dummy {
	token: i64,
	room_id: i64,
	message_id: i64,
	text: String,
	pending_edit_text: Option<String>,
	arrived_message_id: i64,
	editing: bool,
}

struct QueuedEdit {
	room_id: i64,
	message_id: i64,
	original_text: String,
	edited_text: String,
}

struct Profile {
	name: Option<String>,
	icon: Option<gdk_pixbuf::Pixbuf>,
	fetching: bool,
}

struct App {
	config: Config,
	auth: Auth,
	window: gtk::Window,
	group_bar: gtk::Box,
	left_list: gtk::ListBox,
	left_header: gtk::Label,
	left_menu_button: gtk::Button,
	chat_title: gtk::Label,
	member_icon_scroll: gtk::ScrolledWindow,
	member_icon_box: gtk::Box,
	msg_list: gtk::ListBox,
	msg_scroll: gtk::ScrolledWindow,
	right_stack: gtk::Stack,
	entry: gtk::Entry,
	send_button: gtk::Button,
	self_icon: gtk::Image,
	self_name: gtk::Label,
	home_dm_entry: gtk::Entry,
	dm_list_data: Vec<DmEntry>,
	group_list_data: Vec<GroupEntry>,
	room_list_data: Vec<RoomEntry>,
	group_user_list_data: Vec<GroupUserEntry>,
	group_user_loading: bool,
	group_user_fetch_serial: u64,
	//一覧取得中に届いたUSER_STATUS。一覧応答より新しいので応答へ上書きする
	pending_user_status: HashMap<(i64, i64), bool>,
	current_is_home: bool,
	current_group_id: i64,
	current_room_id: Option<i64>,
	current_room_title: String,
	rows: Vec<MessageRow>,
	oldest_message_id: Option<i64>,
	loading: bool,
	loading_initial: bool,
	no_older: bool,
	room_generation: u64,
	self_user_id: i64,
	self_display_name: String,
	unread: HashMap<i64, i32>,
	deleted_id_set: Vec<i64>,
	pending_event_list: Vec<Value>,
	pending_update: HashMap<i64, String>,
	fetching_id_set: HashSet<i64>,
	dummy_list: Vec<Dummy>,
	dummy_token_next: i64,
	queued_edit_list: Vec<QueuedEdit>,
	editing_active: bool,
	editing_dummy_token: i64,
	editing_message_id: i64,
	editing_original_text: String,
	editing_saved_draft: String,
	profile_map: HashMap<i64, Profile>,
	//左一覧再構築中のrow-selected再入を弾くためのフラグ(Appのborrow外で読める形)
	left_rebuilding: Rc<Cell<bool>>,
	//過去履歴を上へ挿入したときのスクロール位置保持用(旧upper, 旧value)。
	//size-allocateで増えた分だけvalueをずらす。borrow外で読める形にする
	pending_scroll_restore: Rc<Cell<Option<(f64, f64)>>>,
	//過去履歴の挿入中は下端追従を止める
	inserting_older: bool,
	//モーダルダイアログ表示中はジョブ・イベント処理を止めるための深さ。
	//dialog.run()は入れ子のメインループを回すので、表示中にポーリングが
	//発火するとborrow保持中のAppをborrow_mutしてpanicがCフレームを貫通する。
	//borrow外で読める形にする
	modal_depth: Rc<Cell<i32>>,
	//選択可能ラベルをクリックしたイベント(時刻, ルート座標x, y)。
	//window側の選択解除で、クリックしたラベル自身の選択を消さないための目印。
	//イベントのwindowはラベル内部の選択用windowでlabel.window()と一致しないため、
	//windowの比較ではクリック先を判定できない。borrow外で読める形にする
	selection_label_press: Rc<Cell<(u32, i32, i32)>>,
	job_sender: Sender<Job>,
}

type SharedApp = Rc<RefCell<App>>;

fn value_i64(value: Option<&Value>) -> Option<i64> {
	value.and_then(|v| v.as_i64())
}

fn value_text(value: Option<&Value>) -> Option<String> {
	match value {
		Some(Value::String(text)) => Some(text.clone()),
		Some(Value::I64(number)) => Some(number.to_string()),
		Some(Value::I32(number)) => Some(number.to_string()),
		_ => None,
	}
}

fn text_is_blank(text: &str) -> bool {
	text.chars()
		.all(|c| c.is_whitespace() || c == '\u{3000}')
}

//GET /api/group/{ID}/user のUSER一覧を読む。参加順を保ち、重複は最初のものを残す。
//USERが無い古い応答では互換用のUSER_ID配列をオフライン扱いで読む
fn parse_group_user_list(root: &Value) -> Vec<GroupUserEntry> {
	let mut user_list: Vec<GroupUserEntry> = Vec::new();
	if let Some(array) = root.get("USER").and_then(|v| v.as_array()) {
		for item in array {
			if let Some(user_id) = value_i64(item.get("USER_ID")) {
				if user_list.iter().any(|user| user.user_id == user_id) == false {
					user_list.push(GroupUserEntry {
						user_id,
						is_online: item
							.get("IS_ONLINE")
							.and_then(|v| v.as_bool())
							.unwrap_or(false),
					});
				}
			}
		}
		return user_list;
	}
	if let Some(array) = root.get("USER_ID").and_then(|v| v.as_array()) {
		for item in array {
			if let Some(user_id) = item.as_i64() {
				if user_list.iter().any(|user| user.user_id == user_id) == false {
					user_list.push(GroupUserEntry {
						user_id,
						is_online: false,
					});
				}
			}
		}
	}
	user_list
}

//USER_STATUS EVENTから(グループID, ユーザーID, オンラインか)を読む
fn parse_user_status_event(frame: &Value) -> Option<(i64, i64, bool)> {
	let group_id = frame
		.get("GROUP")
		.and_then(|group| value_i64(group.get("ID")))?;
	let user = frame.get("USER")?;
	let user_id = value_i64(user.get("ID"))?;
	let is_online = user.get("IS_ONLINE").and_then(|v| v.as_bool())?;
	Some((group_id, user_id, is_online))
}

fn apply_user_status(
	user_list: &mut Vec<GroupUserEntry>,
	user_id: i64,
	is_online: bool,
) {
	if let Some(user) = user_list.iter_mut().find(|user| user.user_id == user_id) {
		user.is_online = is_online;
	} else {
		user_list.push(GroupUserEntry {
			user_id,
			is_online,
		});
	}
}

//---------- メッセージ見出しの時刻 ----------
//CREATE_ATはISO_OFFSET_DATE_TIME(+09:00)。表示はその壁時計のまま、
//相対時刻の計算だけオフセットを引いてepoch秒にする
fn now_epoch() -> i64 {
	match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
		Ok(duration) => duration.as_secs() as i64,
		Err(_) => 0,
	}
}

//1970-01-01からの日数(Howard Hinnantのdays_from_civil)
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
	let year = if month <= 2 { year - 1 } else { year };
	let era = if year >= 0 { year } else { year - 399 } / 400;
	let year_of_era = year - era * 400;
	let month_prime = if month > 2 { month - 3 } else { month + 9 };
	let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
	let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
	era * 146097 + day_of_era - 719468
}

//戻り値は(年,月,日,時,分,秒,epoch秒)。解釈できなければNone
fn parse_create_at(text: &str) -> Option<(i64, i64, i64, i64, i64, i64, i64)> {
	let bytes = text.as_bytes();
	if bytes.len() < 19 {
		return None;
	}
	if bytes[4] != b'-'
		|| bytes[7] != b'-'
		|| (bytes[10] != b'T' && bytes[10] != b' ')
		|| bytes[13] != b':'
		|| bytes[16] != b':'
	{
		return None;
	}
	let number = |start: usize, len: usize| -> Option<i64> {
		let mut value: i64 = 0;
		for byte in bytes.iter().skip(start).take(len) {
			if byte.is_ascii_digit() == false {
				return None;
			}
			value = value * 10 + (byte - b'0') as i64;
		}
		Some(value)
	};
	let year = number(0, 4)?;
	let month = number(5, 2)?;
	let day = number(8, 2)?;
	let hour = number(11, 2)?;
	let minute = number(14, 2)?;
	let second = number(17, 2)?;
	if (1..=12).contains(&month) == false
		|| (1..=31).contains(&day) == false
		|| hour > 23
		|| minute > 59
		|| second > 60
	{
		return None;
	}
	//小数秒を飛ばしてオフセットを読む。無ければサーバー時刻のJSTとみなす
	let mut pos = 19;
	if pos < bytes.len() && bytes[pos] == b'.' {
		pos += 1;
		while pos < bytes.len() && bytes[pos].is_ascii_digit() {
			pos += 1;
		}
	}
	let mut offset_second: i64 = 9 * 3600;
	if pos < bytes.len() {
		if bytes[pos] == b'Z' {
			offset_second = 0;
		} else if bytes[pos] == b'+' || bytes[pos] == b'-' {
			let sign: i64 = if bytes[pos] == b'-' { -1 } else { 1 };
			//+09:00 / +0900 / +09 の形を受ける
			let digit_list: Vec<u8> = bytes[pos + 1..]
				.iter()
				.filter(|b| b.is_ascii_digit())
				.cloned()
				.collect();
			if digit_list.len() < 2 {
				return None;
			}
			let offset_hour = ((digit_list[0] - b'0') * 10 + (digit_list[1] - b'0')) as i64;
			let offset_minute = if digit_list.len() >= 4 {
				((digit_list[2] - b'0') * 10 + (digit_list[3] - b'0')) as i64
			} else {
				0
			};
			offset_second = sign * (offset_hour * 3600 + offset_minute * 60);
		} else {
			return None;
		}
	}
	let epoch = days_from_civil(year, month, day) * 86400 + hour * 3600 + minute * 60 + second
		- offset_second;
	Some((year, month, day, hour, minute, second, epoch))
}

//経過秒を単位付きにする。月は30日、年は365日で数える
fn relative_time_text(create_epoch: i64, now: i64) -> String {
	//時計のずれで未来になっても0秒前で止める
	let diff = (now - create_epoch).max(0);
	if diff < 60 {
		format!("{}秒前", diff)
	} else if diff < 3600 {
		format!("{}分前", diff / 60)
	} else if diff < 86400 {
		format!("{}時間前", diff / 3600)
	} else if diff < 86400 * 30 {
		format!("{}日前", diff / 86400)
	} else if diff < 86400 * 365 {
		format!("{}ヶ月前", diff / (86400 * 30))
	} else {
		format!("{}年前", diff / (86400 * 365))
	}
}

//{名前} {0000年00月00日 00時00分00秒} (n秒前)
fn message_head_text(name: &str, create_at: &str, now: i64) -> String {
	match parse_create_at(create_at) {
		Some((year, month, day, hour, minute, second, epoch)) => format!(
			"{} {:04}年{:02}月{:02}日 {:02}時{:02}分{:02}秒 ({})",
			name,
			year,
			month,
			day,
			hour,
			minute,
			second,
			relative_time_text(epoch, now)
		),
		None => {
			if create_at.is_empty() {
				name.to_string()
			} else {
				format!("{} {}", name, create_at)
			}
		}
	}
}

//epoch秒からJSTの日付文字列(0000年00月00日)を作る。ダミーの日付区切り用
fn jst_date_text(epoch: i64) -> String {
	let days = (epoch + 9 * 3600).div_euclid(86400);
	//days_from_civilの逆変換
	let z = days + 719468;
	let era = if z >= 0 { z } else { z - 146096 } / 146097;
	let day_of_era = z - era * 146097;
	let year_of_era =
		(day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146096) / 365;
	let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
	let month_prime = (5 * day_of_year + 2) / 153;
	let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
	let month = if month_prime < 10 {
		month_prime + 3
	} else {
		month_prime - 9
	};
	let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
	format!("{:04}年{:02}月{:02}日", year, month, day)
}

//行の日付区切り用日付。CREATE_ATのローカル日付、ダミーは送信時点のJST日付
fn row_date_text(create_at: &str, dummy_token: i64) -> String {
	if dummy_token != 0 {
		return jst_date_text(now_epoch());
	}
	match parse_create_at(create_at) {
		Some((year, month, day, _, _, _, _)) => {
			format!("{:04}年{:02}月{:02}日", year, month, day)
		}
		None => String::new(),
	}
}

fn show_error(app: &App, detail: &str) {
	let dialog = gtk::MessageDialog::new(
		Some(&app.window),
		gtk::DialogFlags::MODAL,
		gtk::MessageType::Error,
		gtk::ButtonsType::Ok,
		&format!("エラーが発生しました。\n▼詳細\n{}", detail),
	);
	app.modal_depth.set(app.modal_depth.get() + 1);
	dialog.run();
	app.modal_depth.set(app.modal_depth.get() - 1);
	dialog.close();
}

fn prompt_text(app: &App, title: &str, label_text: &str) -> Option<String> {
	let dialog = gtk::Dialog::with_buttons(
		Some(title),
		Some(&app.window),
		gtk::DialogFlags::MODAL,
		&[("キャンセル", gtk::ResponseType::Cancel), ("OK", gtk::ResponseType::Ok)],
	);
	let content = dialog.content_area();
	let label = gtk::Label::new(Some(label_text));
	let entry = gtk::Entry::new();
	content.add(&label);
	content.add(&entry);
	dialog.show_all();
	app.modal_depth.set(app.modal_depth.get() + 1);
	let response = dialog.run();
	app.modal_depth.set(app.modal_depth.get() - 1);
	let text = entry.text().to_string();
	dialog.close();
	if response == gtk::ResponseType::Ok && text.trim().is_empty() == false {
		Some(text)
	} else {
		None
	}
}

//---------- URLリンク化・デコード表示 ----------
fn url_is_body_char(byte: u8) -> bool {
	byte > 0x20
		&& byte < 0x7f
		&& !matches!(
			byte,
			b'<' | b'>' | b'"' | b'\'' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'|' | b'\\'
				| b'^' | b'`'
		)
}

fn find_url(text: &str, start: usize) -> Option<(usize, usize)> {
	let bytes = text.as_bytes();
	let mut index = start;
	while index + 3 < bytes.len() {
		if &bytes[index..index + 3] == b"://" {
			//スキームを前へ辿る
			let mut scheme_start = index;
			while scheme_start > start {
				let byte = bytes[scheme_start - 1];
				if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.') {
					scheme_start -= 1;
				} else {
					break;
				}
			}
			if scheme_start < index && bytes[scheme_start].is_ascii_alphabetic() {
				let mut end = index + 3;
				while end < bytes.len() && url_is_body_char(bytes[end]) {
					end += 1;
				}
				while end > index + 3 && matches!(bytes[end - 1], b'.' | b',' | b';' | b':' | b'!' | b'?') {
					end -= 1;
				}
				if end > index + 3 {
					return Some((scheme_start, end));
				}
			}
		}
		index += 1;
	}
	None
}

fn percent_decode(text: &str) -> Option<String> {
	let bytes = text.as_bytes();
	let mut out = Vec::new();
	let mut index = 0;
	while index < bytes.len() {
		if bytes[index] == b'%'
			&& index + 2 < bytes.len()
			&& (bytes[index + 1] as char).is_ascii_hexdigit()
			&& (bytes[index + 2] as char).is_ascii_hexdigit()
		{
			let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
			out.push(u8::from_str_radix(hex, 16).ok()?);
			index += 3;
		} else {
			out.push(bytes[index]);
			index += 1;
		}
	}
	let decoded = String::from_utf8(out).ok()?;
	if decoded.chars().any(|c| c.is_control()) {
		return None;
	}
	Some(decoded)
}

//punycodeデコード(RFC3492)。xn--ラベル用
fn punycode_decode(label: &str) -> Option<String> {
	let input = label.strip_prefix("xn--")?;
	let (base, rest) = match input.rfind('-') {
		Some(index) => (&input[..index], &input[index + 1..]),
		None => ("", input),
	};
	let mut output: Vec<char> = base.chars().collect();
	let mut n: u32 = 128;
	let mut i: u32 = 0;
	let mut bias: u32 = 72;
	let rest_bytes: Vec<u8> = rest.bytes().collect();
	let mut index = 0;
	fn digit_value(byte: u8) -> Option<u32> {
		match byte {
			b'a'..=b'z' => Some((byte - b'a') as u32),
			b'A'..=b'Z' => Some((byte - b'A') as u32),
			b'0'..=b'9' => Some((byte - b'0') as u32 + 26),
			_ => None,
		}
	}
	fn adapt(mut delta: u32, num_points: u32, first: bool) -> u32 {
		delta = if first { delta / 700 } else { delta / 2 };
		delta += delta / num_points;
		let mut k = 0;
		while delta > 455 {
			delta /= 35;
			k += 36;
		}
		k + (36 * delta) / (delta + 38)
	}
	while index < rest_bytes.len() {
		let old_i = i;
		let mut w: u32 = 1;
		let mut k: u32 = 36;
		loop {
			if index >= rest_bytes.len() {
				return None;
			}
			let digit = digit_value(rest_bytes[index])?;
			index += 1;
			i = i.checked_add(digit.checked_mul(w)?)?;
			let t = if k <= bias {
				1
			} else if k >= bias + 26 {
				26
			} else {
				k - bias
			};
			if digit < t {
				break;
			}
			w = w.checked_mul(36 - t)?;
			k += 36;
		}
		let out_len = output.len() as u32 + 1;
		bias = adapt(i - old_i, out_len, old_i == 0);
		n = n.checked_add(i / out_len)?;
		i %= out_len;
		let ch = char::from_u32(n)?;
		output.insert(i as usize, ch);
		i += 1;
	}
	Some(output.into_iter().collect())
}

fn url_display_text(url: &str) -> String {
	let scheme_end = match url.find("://") {
		Some(index) => index + 3,
		None => return url.to_string(),
	};
	let rest = &url[scheme_end..];
	let authority_end = rest
		.find(['/', '?', '#'])
		.unwrap_or(rest.len());
	let authority = &rest[..authority_end];
	let tail = &rest[authority_end..];
	let host_port = authority.rsplit('@').next().unwrap_or(authority);
	let userinfo = if authority.contains('@') {
		format!("{}@", &authority[..authority.len() - host_port.len() - 1])
	} else {
		String::new()
	};
	let (host, port) = match host_port.rsplit_once(':') {
		Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
			(host, format!(":{}", port))
		}
		_ => (host_port, String::new()),
	};
	let display_host = host
		.split('.')
		.map(|label| {
			if label.to_lowercase().starts_with("xn--") {
				punycode_decode(&label.to_lowercase()).unwrap_or_else(|| label.to_string())
			} else {
				label.to_string()
			}
		})
		.collect::<Vec<_>>()
		.join(".");
	let display_tail = percent_decode(tail).unwrap_or_else(|| tail.to_string());
	let display_userinfo = percent_decode(&userinfo).unwrap_or(userinfo);
	format!(
		"{}{}{}{}{}",
		&url[..scheme_end], display_userinfo, display_host, port, display_tail
	)
}

fn build_message_markup(text: &str) -> String {
	let mut out = String::new();
	let mut pos = 0;
	while let Some((start, end)) = find_url(text, pos) {
		out.push_str(&glib::markup_escape_text(&text[pos..start]));
		let url = &text[start..end];
		out.push_str(&format!(
			"<a href=\"{}\">{}</a>",
			glib::markup_escape_text(url),
			glib::markup_escape_text(&url_display_text(url))
		));
		pos = end;
	}
	out.push_str(&glib::markup_escape_text(&text[pos..]));
	out
}

//---------- アイコン ----------
fn make_circular_pixbuf(source: &gdk_pixbuf::Pixbuf, size: i32) -> gdk_pixbuf::Pixbuf {
	let scaled = source
		.scale_simple(size, size, gdk_pixbuf::InterpType::Bilinear)
		.unwrap_or_else(|| source.clone());
	let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, size, size)
		.expect("surface");
	{
		let context = cairo::Context::new(&surface).expect("context");
		context.arc(
			size as f64 / 2.0,
			size as f64 / 2.0,
			size as f64 / 2.0,
			0.0,
			2.0 * std::f64::consts::PI,
		);
		context.clip();
		context.set_source_pixbuf(&scaled, 0.0, 0.0);
		let _ = context.paint();
	}
	gdk::pixbuf_get_from_surface(&surface, 0, 0, size, size)
		.unwrap_or_else(|| scaled.clone())
}

fn make_default_icon(user_id: i64, name: &str, size: i32) -> gdk_pixbuf::Pixbuf {
	let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, size, size)
		.expect("surface");
	{
		let context = cairo::Context::new(&surface).expect("context");
		let hue = ((user_id.unsigned_abs() * 137) % 360) as f64 / 360.0;
		let (r, g, b) = hsv_to_rgb(hue, 0.45, 0.85);
		context.set_source_rgb(r, g, b);
		context.arc(
			size as f64 / 2.0,
			size as f64 / 2.0,
			size as f64 / 2.0,
			0.0,
			2.0 * std::f64::consts::PI,
		);
		let _ = context.fill();
		let initial = name.chars().next().unwrap_or('?').to_string();
		context.set_source_rgb(1.0, 1.0, 1.0);
		context.select_font_face(
			"UDEV Gothic",
			cairo::FontSlant::Normal,
			cairo::FontWeight::Bold,
		);
		context.set_font_size(size as f64 * 0.5);
		if let Ok(extents) = context.text_extents(&initial) {
			context.move_to(
				size as f64 / 2.0 - extents.width() / 2.0 - extents.x_bearing(),
				size as f64 / 2.0 - extents.height() / 2.0 - extents.y_bearing(),
			);
			let _ = context.show_text(&initial);
		}
	}
	gdk::pixbuf_get_from_surface(&surface, 0, 0, size, size)
		.expect("pixbuf")
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
	let i = (h * 6.0).floor();
	let f = h * 6.0 - i;
	let p = v * (1.0 - s);
	let q = v * (1.0 - f * s);
	let t = v * (1.0 - (1.0 - f) * s);
	match (i as i32) % 6 {
		0 => (v, t, p),
		1 => (q, v, p),
		2 => (p, v, t),
		3 => (p, q, v),
		4 => (t, p, v),
		_ => (v, p, q),
	}
}

impl App {
	fn display_name(&self, user_id: i64) -> String {
		if user_id == self.self_user_id && self.self_display_name.is_empty() == false {
			return self.self_display_name.clone();
		}
		match self.profile_map.get(&user_id).and_then(|p| p.name.clone()) {
			Some(name) => name,
			None => format!("ユーザー {}", user_id),
		}
	}

	fn icon_pixbuf(&self, user_id: i64, size: i32) -> gdk_pixbuf::Pixbuf {
		if let Some(icon) = self
			.profile_map
			.get(&user_id)
			.and_then(|p| p.icon.as_ref())
		{
			return make_circular_pixbuf(icon, size);
		}
		make_default_icon(user_id, &self.display_name(user_id), size)
	}

	fn ensure_profile(&mut self, user_id: i64) {
		let entry = self.profile_map.entry(user_id).or_insert(Profile {
			name: None,
			icon: None,
			fetching: false,
		});
		if entry.fetching || entry.name.is_some() {
			return;
		}
		entry.fetching = true;
		let config = self.config.clone();
		let sender = self.job_sender.clone();
		std::thread::spawn(move || {
			let mut name = None;
			let mut icon_url = None;
			if let Ok(root) = net::unsigned_api(
				&config.account_url,
				"GET",
				&format!("/api/user/{}", user_id),
				None,
			) {
				if let Some(id_dict) = root.get("ID") {
					name = value_text(id_dict.get("NAME"));
					icon_url = value_text(id_dict.get("ICON_URL"));
				}
			}
			if icon_url.is_none() {
				if let Ok(root) = net::unsigned_api(
					&config.account_url,
					"GET",
					&format!("/api/user/{}/icon", user_id),
					None,
				) {
					icon_url = value_text(root.get("URL"));
				}
			}
			let icon_data = icon_url.and_then(|url| net::http_get_url(&url));
			let _ = sender.send(Job::Profile(user_id, name, icon_data));
		});
	}

	fn refresh_profile_display(&mut self, user_id: i64) {
		let name = self.display_name(user_id);
		let pixbuf = self.icon_pixbuf(user_id, 36);
		for row in &self.rows {
			if row.user_id == user_id {
				row.icon.set_from_pixbuf(Some(&pixbuf));
				self.update_row_head(row);
			}
		}
		if user_id == self.self_user_id {
			self.self_name.set_text(&name);
			let self_pixbuf = self.icon_pixbuf(user_id, 40);
			self.self_icon.set_from_pixbuf(Some(&self_pixbuf));
		}
		self.rebuild_left_list();
		self.rebuild_member_icons();
	}

	fn update_row_head(&self, row: &MessageRow) {
		let who = self.display_name(row.user_id);
		let head = if row.dummy_token != 0 {
			format!("{}  送信中…", who)
		} else if row.edit_pending {
			format!("{}  #{}  編集送信中…", who, row.message_id)
		} else {
			message_head_text(&who, &row.create_at, now_epoch())
		};
		if row.head.selection_bounds().is_none() {
			row.head.set_text(&head);
		}
	}
}

//---------- メッセージ行 ----------
//文字選択を解除する
fn clear_label_selection(label: &gtk::Label) {
	label.select_region(0, 0);
}

//選択可能にして、フォーカスが外れたら選択を解除する。
//他の場所をクリックしたときに選択が残らないようにするため
fn make_label_selectable(label: &gtk::Label, app: &SharedApp) {
	label.set_selectable(true);
	label.connect_focus_out_event(|label, _| {
		clear_label_selection(label);
		glib::Propagation::Proceed
	});
	//クリックしたことを記録する。window側の選択解除がこのイベントだけ素通しし、
	//ダブルクリックの単語選択・トリプルクリックの行選択を消さないようにするため
	let selection_label_press = app.borrow().selection_label_press.clone();
	label.connect_button_press_event(move |_, event| {
		let (root_x, root_y) = event.root_coords().unwrap_or((0.0, 0.0));
		selection_label_press.set((event.time(), root_x as i32, root_y as i32));
		glib::Propagation::Proceed
	});
}

fn make_message_row(
	app: &SharedApp,
	message_id: i64,
	user_id: i64,
	text: &str,
	create_at: &str,
	dummy_token: i64,
) -> MessageRow {
	let (pixbuf, head_text) = {
		let borrowed = app.borrow();
		let who = borrowed.display_name(user_id);
		let head = if dummy_token != 0 {
			format!("{}  送信中…", who)
		} else {
			message_head_text(&who, create_at, now_epoch())
		};
		(borrowed.icon_pixbuf(user_id, 36), head)
	};
	let row = gtk::ListBoxRow::new();
	row.set_widget_name("message-row");
	//日付区切り。表示・非表示はrecompute_date_separatorsが決める
	let separator = gtk::Label::new(None);
	separator.set_halign(gtk::Align::Center);
	separator.set_margin_top(7);
	separator.set_margin_bottom(7);
	make_label_selectable(&separator, app);
	//show_allで勝手に表示されないようにする
	separator.set_no_show_all(true);
	separator.hide();
	let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 12);
	let vbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
	let head = gtk::Label::new(Some(&head_text));
	head.set_halign(gtk::Align::Start);
	head.set_ellipsize(pango::EllipsizeMode::End);
	make_label_selectable(&head, app);
	let body = gtk::Label::new(None);
	body.set_line_wrap(true);
	//空白の無い長文・長いURLでも途中で折り返す
	body.set_line_wrap_mode(pango::WrapMode::WordChar);
	make_label_selectable(&body, app);
	body.set_markup(&build_message_markup(text));
	body.set_halign(gtk::Align::Start);
	let window_weak = app.borrow().window.downgrade();
	body.connect_activate_link(move |_, uri| {
		if let Some(window) = window_weak.upgrade() {
			let _ = gtk::show_uri_on_window(Some(&window), uri, gtk::current_event_time());
		}
		glib::Propagation::Stop
	});
	//コピー時はデコード表示URLを元へ戻すため、元本文を保持する
	let original_text = text.to_string();
	body.connect_copy_clipboard(move |label| {
		if let Some((start, end)) = label.selection_bounds() {
			let displayed = label.text().to_string();
			let selected: String = displayed
				.chars()
				.skip(start as usize)
				.take((end - start) as usize)
				.collect();
			let mut restored = selected.clone();
			let mut pos = 0;
			while let Some((url_start, url_end)) = find_url(&original_text, pos) {
				let url = &original_text[url_start..url_end];
				restored = restored.replace(&url_display_text(url), url);
				pos = url_end;
			}
			if restored != selected {
				if let Some(clipboard) = gtk::Clipboard::default(&label.display()) {
					clipboard.set_text(&restored);
				}
			}
		}
	});
	vbox.pack_start(&head, false, false, 0);
	vbox.pack_start(&body, false, false, 0);
	let icon = gtk::Image::from_pixbuf(Some(&pixbuf));
	icon.set_valign(gtk::Align::Start);
	hbox.pack_start(&icon, false, false, 0);
	hbox.pack_start(&vbox, true, true, 0);
	hbox.set_margin_start(14);
	hbox.set_margin_end(14);
	hbox.set_margin_top(7);
	hbox.set_margin_bottom(7);
	let outer_vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
	outer_vbox.pack_start(&separator, false, false, 0);
	outer_vbox.pack_start(&hbox, false, false, 0);
	row.add(&outer_vbox);
	if dummy_token != 0 {
		row.set_opacity(0.45);
	}
	//右クリックメニュー(自分の本物行のみ)
	let app_clone = app.clone();
	row.connect_button_press_event(move |row_widget, event| {
		if event.button() == 3 {
			let (message_id, is_own, is_dummy, edit_pending) = {
				let borrowed = app_clone.borrow();
				match borrowed
					.rows
					.iter()
					.find(|r| r.row == *row_widget)
				{
					Some(found) => (
						found.message_id,
						found.user_id == borrowed.self_user_id,
						found.dummy_token != 0,
						found.edit_pending,
					),
					None => (0, false, true, false),
				}
			};
			if is_own && is_dummy == false && edit_pending == false {
				let menu = gtk::Menu::new();
				let edit_item = gtk::MenuItem::with_label("編集");
				let delete_item = gtk::MenuItem::with_label("削除");
				let app_edit = app_clone.clone();
				edit_item.connect_activate(move |_| {
					start_editing_message(&app_edit, message_id);
				});
				let app_delete = app_clone.clone();
				delete_item.connect_activate(move |_| {
					delete_message(&app_delete, message_id);
				});
				menu.append(&edit_item);
				menu.append(&delete_item);
				menu.show_all();
				menu.popup_at_pointer(Some(event));
			}
			return glib::Propagation::Stop;
		}
		glib::Propagation::Proceed
	});
	MessageRow {
		message_id,
		user_id,
		text: text.to_string(),
		create_at: create_at.to_string(),
		row,
		separator,
		date_text: row_date_text(create_at, dummy_token),
		head,
		body,
		icon,
		dummy_token,
		edit_pending: false,
	}
}

fn scroll_to_bottom(app: &SharedApp) {
	let adjustment = app.borrow().msg_scroll.vadjustment();
	let app_clone = app.clone();
	glib::idle_add_local(move || {
		let adjustment = app_clone.borrow().msg_scroll.vadjustment();
		adjustment.set_value(adjustment.upper() - adjustment.page_size());
		glib::ControlFlow::Break
	});
	let _ = adjustment;
}

fn is_near_bottom(app: &App) -> bool {
	let adjustment = app.msg_scroll.vadjustment();
	adjustment.value() + adjustment.page_size() >= adjustment.upper() - 80.0
}

//日付が変わる境目にだけ区切りを出す。行の追加・削除のたびに呼び直す形で、
//履歴・新着・ページング・削除・ダミー差し替えのどの経路でも重複や欠けが出ない
fn recompute_date_separators(app: &App) {
	let mut previous_date: Option<&str> = None;
	for row in &app.rows {
		if row.date_text.is_empty() {
			row.separator.hide();
			continue;
		}
		if previous_date == Some(row.date_text.as_str()) {
			row.separator.hide();
		} else {
			let text = format!("----------{}----------", row.date_text);
			if row.separator.text().as_str() != text {
				row.separator.set_text(&text);
			}
			row.separator.show();
		}
		previous_date = Some(row.date_text.as_str());
	}
}

fn insert_row_sorted(app: &SharedApp, new_row: MessageRow) {
	let near_bottom = is_near_bottom(&app.borrow());
	let position = {
		let borrowed = app.borrow();
		borrowed
			.rows
			.iter()
			.position(|r| r.dummy_token == 0 && r.message_id > new_row.message_id)
			.unwrap_or(borrowed.rows.len())
	};
	{
		let mut borrowed = app.borrow_mut();
		borrowed.msg_list.insert(&new_row.row, position as i32);
		new_row.row.show_all();
		borrowed.rows.insert(position, new_row);
		recompute_date_separators(&borrowed);
	}
	//過去履歴の上挿入中は下端へ寄せず、スクロール位置保持に任せる
	if near_bottom && app.borrow().inserting_older == false {
		scroll_to_bottom(app);
	}
}

fn remove_row_at(app: &mut App, index: usize) {
	let removed = app.rows.remove(index);
	app.msg_list.remove(&removed.row);
	recompute_date_separators(app);
}

fn clear_message_list(app: &mut App) {
	for row in app.rows.drain(..) {
		app.msg_list.remove(&row.row);
	}
	app.dummy_list.clear();
	app.oldest_message_id = None;
	app.no_older = false;
	app.pending_scroll_restore.set(None);
}

//履歴・単体取得のメッセージ1件を入れる。入れたらtrue
fn insert_message_value(app: &SharedApp, message: &Value) -> bool {
	let message_id = match value_i64(message.get("ID")) {
		Some(id) => id,
		None => return false,
	};
	let user_id = value_i64(message.get("USER_ID")).unwrap_or(0);
	let text = value_text(message.get("TEXT")).unwrap_or_default();
	let create_at = value_text(message.get("CREATE_AT")).unwrap_or_default();
	{
		let borrowed = app.borrow();
		if borrowed.deleted_id_set.contains(&message_id) {
			return false;
		}
		if borrowed
			.rows
			.iter()
			.any(|r| r.dummy_token == 0 && r.message_id == message_id)
		{
			return false;
		}
	}
	app.borrow_mut().ensure_profile(user_id);
	//保留中の編集通知があれば当てる
	let text = match app.borrow_mut().pending_update.remove(&message_id) {
		Some(new_text) => new_text,
		None => text,
	};
	let row = make_message_row(app, message_id, user_id, &text, &create_at, 0);
	insert_row_sorted(app, row);
	handle_dummy_for_message(app, message_id, user_id);
	true
}

//本物が入ったら対応するダミーを消す(自分のメッセージのみ)
fn handle_dummy_for_message(app: &SharedApp, message_id: i64, user_id: i64) {
	let mut patch_list: Vec<(i64, i64, String, String)> = Vec::new();
	{
		let mut borrowed = app.borrow_mut();
		if user_id != borrowed.self_user_id {
			return;
		}
		//ID対応が付いているダミーを優先、無ければ最古の未確定ダミー(FIFO)
		let mut index = borrowed
			.dummy_list
			.iter()
			.position(|d| d.message_id == message_id);
		if index.is_none() {
			index = borrowed
				.dummy_list
				.iter()
				.position(|d| d.message_id == 0 && d.room_id == borrowed.current_room_id.unwrap_or(0));
		}
		if let Some(index) = index {
			if borrowed.dummy_list[index].editing {
				//編集中は消さず到着だけ記録する
				borrowed.dummy_list[index].arrived_message_id = message_id;
				borrowed.dummy_list[index].message_id = message_id;
				return;
			}
			let dummy = borrowed.dummy_list.remove(index);
			if let Some(row_index) = borrowed
				.rows
				.iter()
				.position(|r| r.dummy_token == dummy.token)
			{
				remove_row_at(&mut borrowed, row_index);
			}
			if let Some(edited_text) = dummy.pending_edit_text {
				patch_list.push((dummy.room_id, message_id, edited_text, dummy.text));
			}
		}
		//部屋を離れた後の保留編集
		let mut kept_list = Vec::new();
		for queued in borrowed.queued_edit_list.drain(..) {
			if queued.message_id == message_id {
				patch_list.push((
					queued.room_id,
					message_id,
					queued.edited_text,
					queued.original_text,
				));
			} else {
				kept_list.push(queued);
			}
		}
		borrowed.queued_edit_list = kept_list;
	}
	for (room_id, target_id, edited_text, original_text) in patch_list {
		start_edit_patch(app, room_id, target_id, edited_text, original_text);
	}
}

fn add_dummy_message(app: &SharedApp, room_id: i64, text: &str) -> i64 {
	let token = {
		let mut borrowed = app.borrow_mut();
		let token = borrowed.dummy_token_next;
		borrowed.dummy_token_next += 1;
		borrowed.dummy_list.push(Dummy {
			token,
			room_id,
			message_id: 0,
			text: text.to_string(),
			pending_edit_text: None,
			arrived_message_id: 0,
			editing: false,
		});
		token
	};
	let self_user_id = app.borrow().self_user_id;
	let row = make_message_row(app, 0, self_user_id, text, "", token);
	{
		let mut borrowed = app.borrow_mut();
		borrowed.msg_list.add(&row.row);
		row.row.show_all();
		borrowed.rows.push(row);
		recompute_date_separators(&borrowed);
	}
	scroll_to_bottom(app);
	token
}

fn remove_dummy(app: &SharedApp, token: i64) {
	let mut borrowed = app.borrow_mut();
	borrowed.dummy_list.retain(|d| d.token != token);
	if let Some(index) = borrowed.rows.iter().position(|r| r.dummy_token == token) {
		remove_row_at(&mut borrowed, index);
	}
}

//---------- APIジョブ ----------
fn spawn_job<F>(app: &SharedApp, work: F)
where
	F: FnOnce(&Config, &Auth) -> Job + Send + 'static,
{
	let (config, auth, sender) = {
		let borrowed = app.borrow();
		(
			borrowed.config.clone(),
			borrowed.auth.clone(),
			borrowed.job_sender.clone(),
		)
	};
	std::thread::spawn(move || {
		let job = work(&config, &auth);
		let _ = sender.send(job);
	});
}

fn chat_api(
	config: &Config,
	auth: &Auth,
	method: &str,
	path: &str,
	body: Option<Value>,
) -> ApiResult {
	net::signed_api(auth, &config.chat_url, method, path, body)
}

fn refresh_dm_list(app: &SharedApp) {
	spawn_job(app, |config, auth| {
		Job::DmList(chat_api(config, auth, "GET", "/api/dm", None))
	});
}

fn refresh_group_list(app: &SharedApp) {
	spawn_job(app, |config, auth| {
		Job::GroupList(chat_api(config, auth, "GET", "/api/group", None))
	});
}

fn refresh_room_list(app: &SharedApp, group_id: i64) {
	spawn_job(app, move |config, auth| {
		Job::RoomList(
			group_id,
			chat_api(
				config,
				auth,
				"GET",
				&format!("/api/group/{}/room", group_id),
				None,
			),
		)
	});
}

fn refresh_group_user_list(app: &SharedApp, group_id: i64) {
	let serial = {
		let mut borrowed = app.borrow_mut();
		if borrowed.current_is_home || borrowed.current_group_id != group_id {
			return;
		}
		borrowed.group_user_fetch_serial += 1;
		borrowed.group_user_loading = true;
		//取得開始前の変化はサーバー側の応答に含まれるはずなので、
		//開始後に届いたUSER_STATUSだけを応答へ上書きする
		borrowed
			.pending_user_status
			.retain(|(pending_group_id, _), _| *pending_group_id != group_id);
		borrowed.rebuild_member_icons();
		borrowed.group_user_fetch_serial
	};
	spawn_job(app, move |config, auth| {
		Job::GroupUserList(
			group_id,
			serial,
			chat_api(
				config,
				auth,
				"GET",
				&format!("/api/group/{}/user", group_id),
				None,
			),
		)
	});
}

fn load_history(app: &SharedApp, initial: bool) {
	let (room_id, generation, before_id) = {
		let mut borrowed = app.borrow_mut();
		if borrowed.loading {
			return;
		}
		let room_id = match borrowed.current_room_id {
			Some(id) => id,
			None => return,
		};
		borrowed.loading = true;
		if initial {
			borrowed.loading_initial = true;
		}
		(room_id, borrowed.room_generation, borrowed.oldest_message_id)
	};
	spawn_job(app, move |config, auth| {
		//最新側から取る。初期は最新50件、過去読み込みはBEFORE_IDより古い50件。
		//どちらも新しい順で返るので、表示側でID順に並べて古い順にする
		let mut path = format!(
			"/api/room/{}/message?LIMIT={}&ORDER=DESC",
			room_id, HISTORY_LIMIT
		);
		if initial == false {
			if let Some(before_id) = before_id {
				path.push_str(&format!("&BEFORE_ID={}", before_id));
			}
		}
		Job::History(
			generation,
			room_id,
			initial,
			chat_api(config, auth, "GET", &path, None),
		)
	});
}

fn open_room(app: &SharedApp, room_id: i64, title: &str) {
	{
		let mut borrowed = app.borrow_mut();
		cancel_editing(&mut borrowed);
		borrowed.current_room_id = Some(room_id);
		borrowed.current_room_title = title.to_string();
		borrowed.room_generation += 1;
		borrowed.unread.remove(&room_id);
		clear_message_list(&mut borrowed);
		borrowed.chat_title.set_text(title);
		borrowed.right_stack.set_visible_child_name("chat");
		borrowed.rebuild_left_list();
		borrowed.rebuild_member_icons();
	}
	load_history(app, true);
}

//---------- 送信・編集・削除 ----------
fn on_send(app: &SharedApp) {
	if app.borrow().editing_active {
		commit_editing(app);
		return;
	}
	let (room_id, text) = {
		let borrowed = app.borrow();
		let room_id = match borrowed.current_room_id {
			Some(id) => id,
			None => return,
		};
		(room_id, borrowed.entry.text().to_string())
	};
	if text_is_blank(&text) {
		return;
	}
	app.borrow().entry.set_text("");
	let token = add_dummy_message(app, room_id, &text);
	spawn_job(app, move |config, auth| {
		Job::Send(
			token,
			chat_api(
				config,
				auth,
				"POST",
				&format!("/api/room/{}/message", room_id),
				Some(net::dict_of(vec![("TEXT", Value::String(text))])),
			),
		)
	});
}

fn start_edit_patch(
	app: &SharedApp,
	room_id: i64,
	message_id: i64,
	edited_text: String,
	original_text: String,
) {
	//対象行を薄い色のダミー表示にする
	{
		let mut borrowed = app.borrow_mut();
		if let Some(row) = borrowed
			.rows
			.iter_mut()
			.find(|r| r.dummy_token == 0 && r.message_id == message_id)
		{
			row.edit_pending = true;
			row.text = edited_text.clone();
			row.body.set_markup(&build_message_markup(&edited_text));
			row.row.set_opacity(0.45);
		}
		let row_index = borrowed
			.rows
			.iter()
			.position(|r| r.dummy_token == 0 && r.message_id == message_id);
		if let Some(index) = row_index {
			let head = format!("{}  #{}  編集送信中…", borrowed.display_name(borrowed.self_user_id), message_id);
			borrowed.rows[index].head.set_text(&head);
		}
	}
	spawn_job(app, move |config, auth| {
		Job::Edit(
			room_id,
			message_id,
			edited_text.clone(),
			original_text,
			chat_api(
				config,
				auth,
				"PATCH",
				&format!("/api/room/{}/message/{}", room_id, message_id),
				Some(net::dict_of(vec![("TEXT", Value::String(edited_text))])),
			),
		)
	});
}

fn delete_message(app: &SharedApp, message_id: i64) {
	let room_id = match app.borrow().current_room_id {
		Some(id) => id,
		None => return,
	};
	spawn_job(app, move |config, auth| {
		Job::Delete(chat_api(
			config,
			auth,
			"DELETE",
			&format!("/api/room/{}/message/{}", room_id, message_id),
			None,
		))
	});
}

//---------- 上矢印編集 ----------
fn cancel_editing(app: &mut App) {
	if app.editing_active == false {
		return;
	}
	if app.editing_dummy_token != 0 {
		if let Some(dummy) = app
			.dummy_list
			.iter_mut()
			.find(|d| d.token == app.editing_dummy_token)
		{
			dummy.editing = false;
		}
	}
	app.editing_active = false;
	app.editing_dummy_token = 0;
	app.editing_message_id = 0;
	app.send_button.set_label("送信");
	clear_editing_highlight(app);
}

fn clear_editing_highlight(app: &App) {
	for row in &app.rows {
		row.row.set_widget_name("message-row");
	}
}

fn enter_editing(app: &mut App, row_index: usize) {
	let row = &app.rows[row_index];
	app.editing_active = true;
	app.editing_dummy_token = row.dummy_token;
	app.editing_message_id = row.message_id;
	app.editing_original_text = row.text.clone();
	app.entry.set_text(&row.text);
	app.entry.set_position(-1);
	app.send_button.set_label("決定");
	clear_editing_highlight(app);
	app.rows[row_index].row.set_widget_name("message-row-editing");
	if app.editing_dummy_token != 0 {
		let token = app.editing_dummy_token;
		if let Some(dummy) = app.dummy_list.iter_mut().find(|d| d.token == token) {
			dummy.editing = true;
		}
	}
	app.rows[row_index].row.grab_focus();
	app.entry.grab_focus();
}

//自分の編集可能行のインデックス一覧(古い順)
fn editable_row_index_list(app: &App) -> Vec<usize> {
	app.rows
		.iter()
		.enumerate()
		.filter(|(_, row)| row.user_id == app.self_user_id && row.edit_pending == false)
		.map(|(index, _)| index)
		.collect()
}

fn on_entry_key_press(app: &SharedApp, key: gdk::keys::Key) -> glib::Propagation {
	match key {
		gdk::keys::constants::Up => {
			let mut borrowed = app.borrow_mut();
			if borrowed.editing_active == false {
				if borrowed.entry.text().is_empty() == false {
					return glib::Propagation::Proceed;
				}
				let index_list = editable_row_index_list(&borrowed);
				if let Some(&index) = index_list.last() {
					borrowed.editing_saved_draft = String::new();
					enter_editing(&mut borrowed, index);
					return glib::Propagation::Stop;
				}
				return glib::Propagation::Proceed;
			}
			//書き換えた後は遡らない
			if borrowed.entry.text() != borrowed.editing_original_text {
				return glib::Propagation::Stop;
			}
			let current_index = borrowed.rows.iter().position(|row| {
				(borrowed.editing_dummy_token != 0 && row.dummy_token == borrowed.editing_dummy_token)
					|| (borrowed.editing_dummy_token == 0
						&& row.dummy_token == 0
						&& row.message_id == borrowed.editing_message_id)
			});
			if let Some(current_index) = current_index {
				let index_list = editable_row_index_list(&borrowed);
				if let Some(&index) = index_list.iter().rev().find(|&&i| i < current_index) {
					//前のダミーの編集中フラグを外す
					if borrowed.editing_dummy_token != 0 {
						let token = borrowed.editing_dummy_token;
						if let Some(dummy) =
							borrowed.dummy_list.iter_mut().find(|d| d.token == token)
						{
							dummy.editing = false;
						}
					}
					enter_editing(&mut borrowed, index);
				}
			}
			glib::Propagation::Stop
		}
		gdk::keys::constants::Down => {
			let mut borrowed = app.borrow_mut();
			if borrowed.editing_active == false {
				return glib::Propagation::Proceed;
			}
			if borrowed.entry.text() != borrowed.editing_original_text {
				return glib::Propagation::Stop;
			}
			let current_index = borrowed.rows.iter().position(|row| {
				(borrowed.editing_dummy_token != 0 && row.dummy_token == borrowed.editing_dummy_token)
					|| (borrowed.editing_dummy_token == 0
						&& row.dummy_token == 0
						&& row.message_id == borrowed.editing_message_id)
			});
			if let Some(current_index) = current_index {
				let index_list = editable_row_index_list(&borrowed);
				match index_list.iter().find(|&&i| i > current_index) {
					Some(&index) => {
						if borrowed.editing_dummy_token != 0 {
							let token = borrowed.editing_dummy_token;
							if let Some(dummy) =
								borrowed.dummy_list.iter_mut().find(|d| d.token == token)
							{
								dummy.editing = false;
							}
						}
						enter_editing(&mut borrowed, index);
					}
					None => {
						//最新より下でキャンセル
						let draft = borrowed.editing_saved_draft.clone();
						cancel_editing(&mut borrowed);
						borrowed.entry.set_text(&draft);
					}
				}
			}
			glib::Propagation::Stop
		}
		gdk::keys::constants::Escape => {
			let mut borrowed = app.borrow_mut();
			if borrowed.editing_active {
				let draft = borrowed.editing_saved_draft.clone();
				cancel_editing(&mut borrowed);
				borrowed.entry.set_text(&draft);
				return glib::Propagation::Stop;
			}
			glib::Propagation::Proceed
		}
		_ => glib::Propagation::Proceed,
	}
}

fn start_editing_message(app: &SharedApp, message_id: i64) {
	let mut borrowed = app.borrow_mut();
	if borrowed.editing_active {
		return;
	}
	borrowed.editing_saved_draft = borrowed.entry.text().to_string();
	if let Some(index) = borrowed
		.rows
		.iter()
		.position(|r| r.dummy_token == 0 && r.message_id == message_id)
	{
		enter_editing(&mut borrowed, index);
	}
}

fn commit_editing(app: &SharedApp) {
	let (edited_text, original_text, dummy_token, message_id, room_id) = {
		let borrowed = app.borrow();
		(
			borrowed.entry.text().to_string(),
			borrowed.editing_original_text.clone(),
			borrowed.editing_dummy_token,
			borrowed.editing_message_id,
			borrowed.current_room_id.unwrap_or(0),
		)
	};
	if text_is_blank(&edited_text) {
		return;
	}
	if edited_text == original_text {
		let mut borrowed = app.borrow_mut();
		let draft = borrowed.editing_saved_draft.clone();
		cancel_editing(&mut borrowed);
		borrowed.entry.set_text(&draft);
		return;
	}
	{
		let mut borrowed = app.borrow_mut();
		cancel_editing(&mut borrowed);
		borrowed.entry.set_text("");
	}
	if dummy_token != 0 {
		//ダミー編集:本物が来ていたらその場でPATCH、来ていなければ保留
		let arrived_id = {
			let mut borrowed = app.borrow_mut();
			let mut arrived_id = 0;
			if let Some(dummy) = borrowed
				.dummy_list
				.iter_mut()
				.find(|d| d.token == dummy_token)
			{
				dummy.editing = false;
				if dummy.arrived_message_id != 0 {
					arrived_id = dummy.arrived_message_id;
				} else if dummy.message_id != 0 {
					arrived_id = dummy.message_id;
				} else {
					dummy.pending_edit_text = Some(edited_text.clone());
				}
			}
			if arrived_id == 0 {
				//ダミー表示を編集後の本文にする
				if let Some(row) = borrowed
					.rows
					.iter_mut()
					.find(|r| r.dummy_token == dummy_token)
				{
					row.text = edited_text.clone();
					row.body.set_markup(&build_message_markup(&edited_text));
					let head = "送信中・編集保留…".to_string();
					row.head.set_text(&head);
				}
			}
			arrived_id
		};
		if arrived_id != 0 {
			remove_dummy(app, dummy_token);
			start_edit_patch(app, room_id, arrived_id, edited_text, original_text);
		}
		return;
	}
	start_edit_patch(app, room_id, message_id, edited_text, original_text);
}

//---------- ストリーミングEVENT ----------
fn handle_stream_event(app: &SharedApp, frame: &Value) {
	let event_name = frame
		.get("EVENT")
		.and_then(|v| v.as_str())
		.unwrap_or("")
		.to_string();
	//オンライン状態は履歴読み込み中でも遅らせず反映する。
	//一覧取得中に届いた分はpendingへ残し、応答より新しい状態として上書きする
	if event_name == "USER_STATUS" {
		if let Some((group_id, user_id, is_online)) = parse_user_status_event(frame) {
			let mut borrowed = app.borrow_mut();
			if borrowed.current_is_home == false && borrowed.current_group_id == group_id {
				borrowed
					.pending_user_status
					.insert((group_id, user_id), is_online);
				apply_user_status(
					&mut borrowed.group_user_list_data,
					user_id,
					is_online,
				);
				borrowed.ensure_profile(user_id);
				borrowed.rebuild_member_icons();
			}
		}
		return;
	}
	if app.borrow().loading_initial {
		app.borrow_mut().pending_event_list.push(frame.clone());
		return;
	}
	let room_id = frame
		.get("ROOM")
		.and_then(|room| value_i64(room.get("ID")));
	let message_id = match frame
		.get("MESSAGE")
		.and_then(|message| value_i64(message.get("ID")))
	{
		Some(id) => id,
		None => return,
	};
	let new_text = frame
		.get("MESSAGE")
		.and_then(|message| value_text(message.get("NEW_TEXT")));
	let peer_user_id = frame
		.get("DM")
		.and_then(|dm| value_i64(dm.get("PEER_USER_ID")));
	let current_room_id = app.borrow().current_room_id;
	let is_current_room = room_id.is_some() && room_id == current_room_id;

	//未知のDM相手を覚える
	if let (Some(room_id), Some(peer_user_id)) = (room_id, peer_user_id) {
		let mut borrowed = app.borrow_mut();
		if borrowed
			.dm_list_data
			.iter()
			.any(|dm| dm.room_id == room_id)
			== false
		{
			borrowed.dm_list_data.push(DmEntry {
				user_id: peer_user_id,
				room_id,
			});
			borrowed.ensure_profile(peer_user_id);
			borrowed.rebuild_left_list();
		}
	}

	match event_name.as_str() {
		"NEW_MESSAGE" => {
			if is_current_room {
				fetch_message_detail(app, message_id);
			} else if let Some(room_id) = room_id {
				let mut borrowed = app.borrow_mut();
				*borrowed.unread.entry(room_id).or_insert(0) += 1;
				borrowed.rebuild_left_list();
			}
		}
		"UPDATE_MESSAGE" => {
			if is_current_room == false {
				return;
			}
			match new_text {
				Some(new_text) => {
					let mut borrowed = app.borrow_mut();
					let mut found = false;
					for row in borrowed.rows.iter_mut() {
						if row.dummy_token == 0 && row.message_id == message_id {
							row.text = new_text.clone();
							row.body.set_markup(&build_message_markup(&new_text));
							row.edit_pending = false;
							row.row.set_opacity(1.0);
							found = true;
						}
					}
					if found {
						let index_list: Vec<usize> = borrowed
							.rows
							.iter()
							.enumerate()
							.filter(|(_, r)| r.dummy_token == 0 && r.message_id == message_id)
							.map(|(i, _)| i)
							.collect();
						for index in index_list {
							borrowed.update_row_head(&borrowed.rows[index]);
						}
					} else {
						borrowed.pending_update.insert(message_id, new_text);
					}
				}
				None => fetch_message_detail(app, message_id),
			}
		}
		"DELETE_MESSAGE" => {
			let mut borrowed = app.borrow_mut();
			borrowed.deleted_id_set.push(message_id);
			if borrowed.deleted_id_set.len() > 256 {
				borrowed.deleted_id_set.remove(0);
			}
			if let Some(index) = borrowed
				.rows
				.iter()
				.position(|r| r.dummy_token == 0 && r.message_id == message_id)
			{
				remove_row_at(&mut borrowed, index);
			}
		}
		_ => {}
	}
}

fn fetch_message_detail(app: &SharedApp, message_id: i64) {
	{
		let mut borrowed = app.borrow_mut();
		if borrowed.fetching_id_set.contains(&message_id) {
			return;
		}
		borrowed.fetching_id_set.insert(message_id);
	}
	spawn_job(app, move |config, auth| {
		Job::MessageDetail(
			message_id,
			chat_api(
				config,
				auth,
				"GET",
				&format!("/api/message/{}", message_id),
				None,
			),
		)
	});
}

fn flush_pending_event_list(app: &SharedApp) {
	let event_list: Vec<Value> = std::mem::take(&mut app.borrow_mut().pending_event_list);
	for frame in &event_list {
		handle_stream_event(app, frame);
	}
}

//---------- 左一覧・グループバー ----------
impl App {
	fn rebuild_left_list(&self) {
		//再構築で選択行が消えるとrow-selectedが同期再発火する。
		//borrow_mut保持中にハンドラがborrowするとpanicがCフレームを貫通するので弾く
		self.left_rebuilding.set(true);
		let mut selected_row = None;
		for child in self.left_list.children() {
			self.left_list.remove(&child);
		}
		//ホーム（DM）ではグループメニューを出さない
		self.left_menu_button.set_visible(self.current_is_home == false);
		if self.current_is_home {
			self.left_header.set_text("ホーム");
			for dm in &self.dm_list_data {
				let name = self.display_name(dm.user_id);
				let unread = self.unread.get(&dm.room_id).copied().unwrap_or(0);
				let label_text = if unread > 0 {
					format!("{} ({})", name, unread)
				} else {
					name
				};
				let row = gtk::ListBoxRow::new();
				let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
				let icon = gtk::Image::from_pixbuf(Some(&self.icon_pixbuf(dm.user_id, 32)));
				let label = gtk::Label::new(Some(&label_text));
				label.set_ellipsize(pango::EllipsizeMode::End);
				label.set_halign(gtk::Align::Start);
				hbox.pack_start(&icon, false, false, 0);
				hbox.pack_start(&label, true, true, 0);
				hbox.set_margin_start(8);
				hbox.set_margin_end(8);
				hbox.set_margin_top(4);
				hbox.set_margin_bottom(4);
				row.add(&hbox);
				unsafe {
					row.set_data("room-id", dm.room_id);
					row.set_data("title", self.display_name(dm.user_id));
				}
				if self.current_room_id == Some(dm.room_id) {
					selected_row = Some(row.clone());
				}
				self.left_list.add(&row);
			}
		} else {
			let group_name = self
				.group_list_data
				.iter()
				.find(|g| g.id == self.current_group_id)
				.map(|g| g.name.clone())
				.unwrap_or_default();
			self.left_header.set_text(&group_name);
			for room in &self.room_list_data {
				let unread = self.unread.get(&room.id).copied().unwrap_or(0);
				let label_text = if unread > 0 {
					format!("{} ({})", room.name, unread)
				} else {
					room.name.clone()
				};
				let row = gtk::ListBoxRow::new();
				let label = gtk::Label::new(Some(&label_text));
				label.set_ellipsize(pango::EllipsizeMode::End);
				label.set_halign(gtk::Align::Start);
				label.set_margin_start(8);
				label.set_margin_top(4);
				label.set_margin_bottom(4);
				row.add(&label);
				unsafe {
					row.set_data("room-id", room.id);
					row.set_data("title", room.name.clone());
				}
				if self.current_room_id == Some(room.id) {
					selected_row = Some(row.clone());
				}
				self.left_list.add(&row);
			}
		}
		self.left_list.show_all();
		//再構築で消えた選択状態を戻す。left_rebuildingが立っている間は
		//row-selectedハンドラが弾くので、部屋を開き直すことはない
		if let Some(row) = selected_row.as_ref() {
			self.left_list.select_row(Some(row));
		}
		self.left_rebuilding.set(false);
	}

	fn rebuild_member_icons(&self) {
		for child in self.member_icon_box.children() {
			self.member_icon_box.remove(&child);
		}
		//グループ部屋を開いているときだけ、部屋名の横にメンバーアイコンを並べる。
		//DMとグループ未選択（部屋未選択）では出さない
		if self.current_is_home || self.current_room_id.is_none() {
			self.member_icon_scroll.hide();
			return;
		}
		if self.group_user_list_data.is_empty() {
			if self.group_user_loading {
				let label = gtk::Label::new(Some("メンバー読み込み中…"));
				label.set_valign(gtk::Align::Center);
				self.member_icon_box.pack_start(&label, false, false, 0);
			}
		} else {
			//参加順のまま並べる。オフラインはアイコンを薄くし、
			//右下の状態ドットとツールチップでも分かるようにする
			for user in &self.group_user_list_data {
				let overlay = gtk::Overlay::new();
				let icon = gtk::Image::from_pixbuf(Some(&self.icon_pixbuf(user.user_id, 28)));
				if user.is_online == false {
					icon.set_opacity(0.35);
				}
				overlay.add(&icon);
				let status_dot = gtk::Label::new(None);
				status_dot.set_markup(if user.is_online {
					"<span foreground=\"#2EAD33\" size=\"8000\">●</span>"
				} else {
					"<span foreground=\"#999999\" size=\"8000\">●</span>"
				});
				status_dot.set_halign(gtk::Align::End);
				status_dot.set_valign(gtk::Align::End);
				overlay.add_overlay(&status_dot);
				overlay.set_overlay_pass_through(&status_dot, true);
				let tooltip = format!(
					"{}（{}）",
					self.display_name(user.user_id),
					if user.is_online {
						"オンライン"
					} else {
						"オフライン"
					}
				);
				icon.set_tooltip_text(Some(&tooltip));
				overlay.set_tooltip_text(Some(&tooltip));
				self.member_icon_box.pack_start(&overlay, false, false, 0);
			}
		}
		self.member_icon_scroll.show();
		self.member_icon_box.show_all();
	}

	fn rebuild_group_bar(&self, app: &SharedApp) {
		for child in self.group_bar.children() {
			self.group_bar.remove(&child);
		}
		let home_button = gtk::Button::with_label("⌂");
		home_button.set_widget_name(if self.current_is_home {
			"group-icon-selected"
		} else {
			"group-icon"
		});
		home_button.set_size_request(48, 48);
		home_button.set_tooltip_text(Some("ホーム"));
		let app_home = app.clone();
		home_button.connect_clicked(move |_| {
			//クリック処理中にボタン自身を破棄するとGTK内部が解放済みウィジェットを触る
			let app_home = app_home.clone();
			glib::idle_add_local_once(move || select_home(&app_home));
		});
		self.group_bar.pack_start(&home_button, false, false, 0);
		for group in &self.group_list_data {
			let initial = group.name.chars().next().unwrap_or('?').to_string();
			let button = gtk::Button::with_label(&initial);
			let selected = self.current_is_home == false && self.current_group_id == group.id;
			button.set_widget_name(if selected {
				"group-icon-selected"
			} else {
				"group-icon"
			});
			button.set_size_request(48, 48);
			let mut tooltip = group.name.clone();
			if group.accepted == false {
				tooltip.push_str("（承認待ち）");
			}
			if group.owner_id != 0 && group.owner_id == self.self_user_id {
				tooltip.push_str("（オーナー）");
			}
			button.set_tooltip_text(Some(&tooltip));
			let group_id = group.id;
			let app_group = app.clone();
			button.connect_clicked(move |_| {
				let app_group = app_group.clone();
				glib::idle_add_local_once(move || select_group(&app_group, group_id));
			});
			self.group_bar.pack_start(&button, false, false, 0);
		}
		let plus_button = gtk::Button::with_label("+");
		plus_button.set_widget_name("group-icon");
		plus_button.set_size_request(48, 48);
		let app_plus = app.clone();
		plus_button.connect_clicked(move |button| {
			show_create_menu(&app_plus, button);
		});
		self.group_bar.pack_start(&plus_button, false, false, 0);
		self.group_bar.show_all();
	}
}

fn select_home(app: &SharedApp) {
	{
		let mut borrowed = app.borrow_mut();
		cancel_editing(&mut borrowed);
		borrowed.current_is_home = true;
		borrowed.current_room_id = None;
		borrowed.room_generation += 1;
		borrowed.group_user_list_data.clear();
		borrowed.group_user_loading = false;
		borrowed.group_user_fetch_serial += 1;
		borrowed.pending_user_status.clear();
		clear_message_list(&mut borrowed);
		borrowed.right_stack.set_visible_child_name("home");
		borrowed.rebuild_left_list();
		borrowed.rebuild_member_icons();
		borrowed.rebuild_group_bar(app);
	}
	refresh_dm_list(app);
}

fn select_group(app: &SharedApp, group_id: i64) {
	{
		let mut borrowed = app.borrow_mut();
		cancel_editing(&mut borrowed);
		borrowed.current_is_home = false;
		borrowed.current_group_id = group_id;
		borrowed.current_room_id = None;
		borrowed.room_generation += 1;
		borrowed.room_list_data.clear();
		borrowed.group_user_list_data.clear();
		borrowed.group_user_loading = true;
		clear_message_list(&mut borrowed);
		borrowed.right_stack.set_visible_child_name("empty");
		borrowed.rebuild_left_list();
		borrowed.rebuild_member_icons();
		borrowed.rebuild_group_bar(app);
	}
	refresh_room_list(app, group_id);
	refresh_group_user_list(app, group_id);
}

fn show_create_menu(app: &SharedApp, button: &gtk::Button) {
	let menu = gtk::Menu::new();
	let create_item = gtk::MenuItem::with_label("グループを作成");
	let join_item = gtk::MenuItem::with_label("グループに参加申請");
	let app_create = app.clone();
	create_item.connect_activate(move |_| {
		let name = {
			let borrowed = app_create.borrow();
			prompt_text(&borrowed, "グループを作成", "グループ名")
		};
		if let Some(name) = name {
			spawn_job(&app_create, move |config, auth| {
				Job::GroupCreate(chat_api(
					config,
					auth,
					"POST",
					"/api/group",
					Some(net::dict_of(vec![("NAME", Value::String(name))])),
				))
			});
		}
	});
	let app_join = app.clone();
	join_item.connect_activate(move |_| {
		let id_text = {
			let borrowed = app_join.borrow();
			prompt_text(&borrowed, "グループに参加申請", "グループID")
		};
		if let Some(id_text) = id_text {
			if let Ok(group_id) = id_text.trim().parse::<i64>() {
				spawn_job(&app_join, move |config, auth| {
					Job::Join(chat_api(
						config,
						auth,
						"POST",
						&format!("/api/group/{}/join", group_id),
						None,
					))
				});
			}
		}
	});
	menu.append(&create_item);
	menu.append(&join_item);
	menu.show_all();
	menu.popup_at_widget(button, gdk::Gravity::NorthWest, gdk::Gravity::SouthWest, None);
}

fn show_left_header_menu(app: &SharedApp, button: &gtk::Button) {
	let menu = gtk::Menu::new();
	let copy_id_item = gtk::MenuItem::with_label("グループIDをコピー");
	let room_item = gtk::MenuItem::with_label("部屋を作成");
	let request_item = gtk::MenuItem::with_label("承認待ち一覧 (オーナー)");
	copy_id_item.set_sensitive(app.borrow().current_is_home == false);
	let app_copy_id = app.clone();
	copy_id_item.connect_activate(move |item| {
		let (is_home, group_id) = {
			let borrowed = app_copy_id.borrow();
			(borrowed.current_is_home, borrowed.current_group_id)
		};
		if is_home {
			return;
		}
		if let Some(clipboard) = gtk::Clipboard::default(&item.display()) {
			clipboard.set_text(&group_id.to_string());
		}
	});
	let app_room = app.clone();
	room_item.connect_activate(move |_| {
		let (is_home, group_id) = {
			let borrowed = app_room.borrow();
			(borrowed.current_is_home, borrowed.current_group_id)
		};
		if is_home {
			let borrowed = app_room.borrow();
			show_error(&borrowed, "グループを選択してから作成してください");
			return;
		}
		let name = {
			let borrowed = app_room.borrow();
			prompt_text(&borrowed, "部屋を作成", "部屋名")
		};
		if let Some(name) = name {
			spawn_job(&app_room, move |config, auth| {
				Job::RoomCreate(
					group_id,
					chat_api(
						config,
						auth,
						"POST",
						&format!("/api/group/{}/room", group_id),
						Some(net::dict_of(vec![("NAME", Value::String(name))])),
					),
				)
			});
		}
	});
	let app_request = app.clone();
	request_item.connect_activate(move |_| {
		let (is_home, group_id) = {
			let borrowed = app_request.borrow();
			(borrowed.current_is_home, borrowed.current_group_id)
		};
		if is_home {
			return;
		}
		spawn_job(&app_request, move |config, auth| {
			Job::JoinRequestList(
				group_id,
				chat_api(
					config,
					auth,
					"GET",
					&format!("/api/group/{}/join", group_id),
					None,
				),
			)
		});
	});
	menu.append(&copy_id_item);
	menu.append(&room_item);
	menu.append(&request_item);
	menu.show_all();
	//MenuButtonのclicked内でset_popupすると、ポップアップの
	//トグル処理が先に終わっていてメニューが開かないため、
	//通常ボタンからpopup_at_widgetで出す
	menu.popup_at_widget(button, gdk::Gravity::NorthWest, gdk::Gravity::SouthWest, None);
}

//---------- ジョブ結果処理 ----------
fn handle_job(app: &SharedApp, job: Job) {
	match job {
		Job::DmList(result) => match result {
			Ok(root) => {
				let mut borrowed = app.borrow_mut();
				borrowed.dm_list_data.clear();
				if let Some(array) = root.get("DM").and_then(|v| v.as_array()) {
					for item in array {
						if let (Some(user_id), Some(room_id)) = (
							value_i64(item.get("USER_ID")),
							value_i64(item.get("ROOM_ID")),
						) {
							borrowed.dm_list_data.push(DmEntry { user_id, room_id });
							borrowed.ensure_profile(user_id);
						}
					}
				}
				borrowed.rebuild_left_list();
			}
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::GroupList(result) => match result {
			Ok(root) => {
				let mut borrowed = app.borrow_mut();
				borrowed.group_list_data.clear();
				if let Some(array) = root.get("GROUP_JOIN").and_then(|v| v.as_array()) {
					for item in array {
						if let Some(group) = item.get("GROUP") {
							if let Some(id) = value_i64(group.get("ID")) {
								borrowed.group_list_data.push(GroupEntry {
									id,
									owner_id: value_i64(group.get("OWNER")).unwrap_or(0),
									name: value_text(group.get("NAME")).unwrap_or_default(),
									accepted: item
										.get("ACCEPTED")
										.and_then(|v| v.as_bool())
										.unwrap_or(true),
								});
							}
						}
					}
				}
				borrowed.rebuild_group_bar(app);
				borrowed.rebuild_left_list();
			}
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::RoomList(group_id, result) => match result {
			Ok(root) => {
				let mut borrowed = app.borrow_mut();
				if borrowed.current_is_home || borrowed.current_group_id != group_id {
					return;
				}
				borrowed.room_list_data.clear();
				if let Some(array) = root.get("ROOM").and_then(|v| v.as_array()) {
					for item in array {
						if let Some(id) = value_i64(item.get("ID")) {
							borrowed.room_list_data.push(RoomEntry {
								id,
								name: value_text(item.get("NAME")).unwrap_or_default(),
							});
						}
					}
				}
				borrowed.rebuild_left_list();
			}
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::GroupUserList(group_id, serial, result) => {
			let is_current = {
				let borrowed = app.borrow();
				borrowed.current_is_home == false
					&& borrowed.current_group_id == group_id
					&& borrowed.group_user_fetch_serial == serial
			};
			if is_current == false {
				return;
			}
			match result {
				Ok(root) => {
					let mut borrowed = app.borrow_mut();
					let mut user_list = parse_group_user_list(&root);
					//取得中に届いたUSER_STATUSは応答より新しい
					let pending_list: Vec<(i64, bool)> = borrowed
						.pending_user_status
						.iter()
						.filter(|((pending_group_id, _), _)| *pending_group_id == group_id)
						.map(|((_, user_id), is_online)| (*user_id, *is_online))
						.collect();
					for (user_id, is_online) in pending_list {
						apply_user_status(&mut user_list, user_id, is_online);
					}
					borrowed
						.pending_user_status
						.retain(|(pending_group_id, _), _| *pending_group_id != group_id);
					borrowed.group_user_list_data = user_list;
					borrowed.group_user_loading = false;
					let user_id_list: Vec<i64> = borrowed
						.group_user_list_data
						.iter()
						.map(|user| user.user_id)
						.collect();
					for user_id in user_id_list {
						borrowed.ensure_profile(user_id);
					}
					borrowed.rebuild_member_icons();
				}
				Err(detail) => {
					{
						let mut borrowed = app.borrow_mut();
						borrowed.group_user_loading = false;
						borrowed.rebuild_member_icons();
					}
					show_error(&app.borrow(), &detail);
				}
			}
		}
		Job::History(generation, room_id, initial, result) => {
			{
				let mut borrowed = app.borrow_mut();
				borrowed.loading = false;
				if borrowed.room_generation != generation
					|| borrowed.current_room_id != Some(room_id)
				{
					borrowed.loading_initial = false;
					return;
				}
			}
			match result {
				Ok(root) => {
					//過去読み込みは上へ挿入するので、挿入前のスクロール位置を
					//覚えておき、size-allocateで増えた分だけずらして見た目を保つ
					let mut scroll_before = None;
					if initial == false {
						let mut borrowed = app.borrow_mut();
						let adjustment = borrowed.msg_scroll.vadjustment();
						scroll_before = Some((adjustment.upper(), adjustment.value()));
						borrowed.inserting_older = true;
					}
					let mut received_count = 0;
					let mut inserted_count = 0;
					if let Some(array) = root.get("LIST").and_then(|v| v.as_array()) {
						received_count = array.len();
						//新しい順で返る。insert_message_valueがID順の位置へ入れるので
						//表示は古い順(上から下へ時系列)になる
						for item in array {
							if insert_message_value(app, item) {
								inserted_count += 1;
							}
						}
					}
					{
						let mut borrowed = app.borrow_mut();
						//一番古い表示中メッセージを次回のBEFORE_IDにする。
						//再接続後の取り直しで既表示分があってもずれない
						borrowed.oldest_message_id = borrowed
							.rows
							.iter()
							.filter(|r| r.dummy_token == 0)
							.map(|r| r.message_id)
							.min();
						//50件未満しか返らなければ、それより古いものは無い
						borrowed.no_older = received_count < HISTORY_LIMIT;
						borrowed.inserting_older = false;
						if inserted_count > 0 {
							if let Some(scroll_before) = scroll_before {
								borrowed.pending_scroll_restore.set(Some(scroll_before));
							}
						}
						borrowed.loading_initial = false;
					}
					if initial {
						scroll_to_bottom(app);
						flush_pending_event_list(app);
					}
				}
				Err(detail) => {
					let mut borrowed = app.borrow_mut();
					borrowed.loading_initial = false;
					//スクロールで繰り返し出さないよう、失敗したら過去読み込みを止める
					if initial == false {
						borrowed.no_older = true;
					}
					drop(borrowed);
					show_error(&app.borrow(), &detail);
				}
			}
		}
		Job::MessageDetail(message_id, result) => {
			app.borrow_mut().fetching_id_set.remove(&message_id);
			match result {
				Ok(root) => {
					let message = root.get("MESSAGE").cloned().unwrap_or(root);
					let room_id = value_i64(message.get("ROOM_ID"));
					if room_id.is_none() || room_id == app.borrow().current_room_id {
						insert_message_value(app, &message);
					}
				}
				Err(detail) => eprintln!("メッセージ単体取得に失敗: {}", detail),
			}
		}
		Job::Send(token, result) => match result {
			Ok(root) => {
				if let Some(message_id) = value_i64(root.get("ID")) {
					let mut patch_list = Vec::new();
					let mut remove_token = false;
					{
						let mut borrowed = app.borrow_mut();
						//本物が既に入っていたらダミーを消す
						let arrived = borrowed
							.rows
							.iter()
							.any(|r| r.dummy_token == 0 && r.message_id == message_id);
						if let Some(dummy) =
							borrowed.dummy_list.iter_mut().find(|d| d.token == token)
						{
							dummy.message_id = message_id;
							if arrived && dummy.editing == false {
								remove_token = true;
								if let Some(edited_text) = dummy.pending_edit_text.take() {
									patch_list.push((
										dummy.room_id,
										message_id,
										edited_text,
										dummy.text.clone(),
									));
								}
							}
						} else {
							//部屋を離れていた場合の保留編集
							for queued in borrowed.queued_edit_list.iter_mut() {
								if queued.message_id == 0 {
									queued.message_id = message_id;
								}
							}
						}
					}
					if remove_token {
						remove_dummy(app, token);
					}
					for (room_id, target_id, edited_text, original_text) in patch_list {
						start_edit_patch(app, room_id, target_id, edited_text, original_text);
					}
				}
			}
			Err(detail) => {
				let text = {
					let borrowed = app.borrow();
					borrowed
						.dummy_list
						.iter()
						.find(|d| d.token == token)
						.map(|d| d.text.clone())
				};
				remove_dummy(app, token);
				if let Some(text) = text {
					let borrowed = app.borrow();
					if borrowed.entry.text().is_empty() {
						borrowed.entry.set_text(&text);
					}
				}
				show_error(&app.borrow(), &detail);
			}
		},
		Job::Edit(_room_id, message_id, _edited_text, original_text, result) => {
			if let Err(detail) = result {
				//元の本文・表示へ戻す
				{
					let mut borrowed = app.borrow_mut();
					for row in borrowed.rows.iter_mut() {
						if row.dummy_token == 0 && row.message_id == message_id {
							row.text = original_text.clone();
							row.body.set_markup(&build_message_markup(&original_text));
							row.edit_pending = false;
							row.row.set_opacity(1.0);
						}
					}
					for row in &borrowed.rows {
						if row.message_id == message_id && row.dummy_token == 0 {
							borrowed.update_row_head(row);
						}
					}
				}
				show_error(&app.borrow(), &detail);
			}
		}
		Job::Delete(result) => {
			if let Err(detail) = result {
				show_error(&app.borrow(), &detail);
			}
		}
		Job::DmOpen(result) => match result {
			Ok(root) => {
				if let (Some(room_id), Some(user_id)) = (
					value_i64(root.get("ROOM_ID")),
					value_i64(root.get("USER_ID")),
				) {
					{
						let mut borrowed = app.borrow_mut();
						if borrowed
							.dm_list_data
							.iter()
							.any(|dm| dm.room_id == room_id)
							== false
						{
							borrowed.dm_list_data.push(DmEntry { user_id, room_id });
						}
						borrowed.ensure_profile(user_id);
						borrowed.current_is_home = true;
						borrowed.rebuild_left_list();
						borrowed.rebuild_group_bar(app);
					}
					let title = app.borrow().display_name(user_id);
					open_room(app, room_id, &title);
				}
			}
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::GroupCreate(result) => match result {
			Ok(_) => refresh_group_list(app),
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::RoomCreate(group_id, result) => match result {
			Ok(root) => {
				let room_id = value_i64(root.get("ID"));
				refresh_room_list(app, group_id);
				if let Some(room_id) = room_id {
					//一覧再取得後に開くため、部屋名は空で開いて後で直す
					open_room(app, room_id, "");
				}
			}
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::Join(result) => match result {
			Ok(_) => refresh_group_list(app),
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::JoinRequestList(group_id, result) => match result {
			Ok(root) => show_join_request_dialog(app, group_id, &root),
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::JoinDecision(result) => match result {
			Ok(_) => refresh_group_list(app),
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::Profile(user_id, name, icon_data) => {
			{
				let mut borrowed = app.borrow_mut();
				let icon = icon_data.and_then(|data| {
					let loader = gdk_pixbuf::PixbufLoader::new();
					loader.write(&data).ok()?;
					loader.close().ok()?;
					loader.pixbuf()
				});
				let entry = borrowed.profile_map.entry(user_id).or_insert(Profile {
					name: None,
					icon: None,
					fetching: false,
				});
				entry.fetching = false;
				if name.is_some() {
					entry.name = name;
				}
				if icon.is_some() {
					entry.icon = icon;
				}
			}
			app.borrow_mut().refresh_profile_display(user_id);
		}
	}
}

fn show_join_request_dialog(app: &SharedApp, group_id: i64, root: &Value) {
	let dialog = gtk::Dialog::with_buttons(
		Some("承認待ち一覧"),
		Some(&app.borrow().window),
		gtk::DialogFlags::MODAL,
		&[("閉じる", gtk::ResponseType::Close)],
	);
	let content = dialog.content_area();
	let list = gtk::ListBox::new();
	let mut has_any = false;
	if let Some(array) = root.get("JOIN_REQUEST").and_then(|v| v.as_array()) {
		for item in array {
			if let Some(user_id) = value_i64(item.get("USER_ID")) {
				has_any = true;
				app.borrow_mut().ensure_profile(user_id);
				let row = gtk::ListBoxRow::new();
				let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
				let label = gtk::Label::new(Some(&format!(
					"{} (#{})",
					app.borrow().display_name(user_id),
					user_id
				)));
				let accept_button = gtk::Button::with_label("承認");
				let reject_button = gtk::Button::with_label("拒否");
				//結果はダイアログを閉じるまで処理されないので、二重押しを防ぐ
				let app_accept = app.clone();
				let reject_for_accept = reject_button.clone();
				accept_button.connect_clicked(move |button| {
					button.set_sensitive(false);
					reject_for_accept.set_sensitive(false);
					spawn_job(&app_accept, move |config, auth| {
						Job::JoinDecision(chat_api(
							config,
							auth,
							"POST",
							&format!("/api/group/{}/join/{}/accept", group_id, user_id),
							None,
						))
					});
				});
				let app_reject = app.clone();
				let accept_for_reject = accept_button.clone();
				reject_button.connect_clicked(move |button| {
					button.set_sensitive(false);
					accept_for_reject.set_sensitive(false);
					spawn_job(&app_reject, move |config, auth| {
						Job::JoinDecision(chat_api(
							config,
							auth,
							"DELETE",
							&format!("/api/group/{}/join/{}", group_id, user_id),
							None,
						))
					});
				});
				hbox.pack_start(&label, true, true, 0);
				hbox.pack_start(&accept_button, false, false, 0);
				hbox.pack_start(&reject_button, false, false, 0);
				row.add(&hbox);
				list.add(&row);
			}
		}
	}
	if has_any == false {
		content.add(&gtk::Label::new(Some("承認待ちはありません")));
	} else {
		content.add(&list);
	}
	dialog.show_all();
	let modal_depth = app.borrow().modal_depth.clone();
	modal_depth.set(modal_depth.get() + 1);
	dialog.run();
	modal_depth.set(modal_depth.get() - 1);
	dialog.close();
}

//---------- 設定ウィンドウ ----------
fn show_settings(app: &SharedApp) {
	let window = gtk::Window::new(gtk::WindowType::Toplevel);
	window.set_title("設定");
	window.set_default_size(480, 360);
	window.set_transient_for(Some(&app.borrow().window));
	let notebook = gtk::Notebook::new();
	for category in ["一般", "外観", "アカウント", "接続"] {
		let page = gtk::Box::new(gtk::Orientation::Vertical, 8);
		page.set_margin_start(12);
		page.set_margin_end(12);
		page.set_margin_top(12);
		let label = gtk::Label::new(Some(match category {
			"アカウント" => "アカウント設定は未実装です",
			"接続" => "接続先は環境変数 RUMICHAT_* で変更できます",
			_ => "未実装です",
		}));
		page.add(&label);
		notebook.append_page(&page, Some(&gtk::Label::new(Some(category))));
	}
	window.add(&notebook);
	window.show_all();
}

//---------- 起動・UI構築 ----------
fn load_app_icon() -> Option<gdk_pixbuf::Pixbuf> {
	let mut path_list: Vec<std::path::PathBuf> = Vec::new();
	if let Some(path) = std::env::var_os("RUMICHAT_ICON_PATH") {
		if path.is_empty() == false {
			path_list.push(std::path::PathBuf::from(path));
		}
	}
	if let Ok(exe) = std::env::current_exe() {
		if let Some(dir) = exe.parent() {
			path_list.push(dir.join("icon.png"));
			//macOSの.app形式(Contents/MacOS/rumichat + Contents/Resources/icon.png)
			path_list.push(dir.join("..").join("Resources").join("icon.png"));
			//Linuxへ/usr/bin + /usr/share/rumichat/icon.pngで入れた場合
			path_list.push(
				dir.join("..")
					.join("share")
					.join("rumichat")
					.join("icon.png"),
			);
		}
	}
	path_list.push(std::path::PathBuf::from("icon.png"));
	#[cfg(not(windows))]
	if let Ok(home) = std::env::var("HOME") {
		path_list.push(
			std::path::PathBuf::from(home)
				.join(".local")
				.join("share")
				.join("icons")
				.join("hicolor")
				.join("256x256")
				.join("apps")
				.join("rumichat.png"),
		);
	}
	for path in path_list {
		if let Ok(pixbuf) = gdk_pixbuf::Pixbuf::from_file(&path) {
			return Some(pixbuf);
		}
	}
	None
}

fn startup_dialog(message: &str, retry_label: Option<&str>) -> bool {
	let mut button_list: Vec<(&str, gtk::ResponseType)> = Vec::new();
	if let Some(label) = retry_label {
		button_list.push((label, gtk::ResponseType::Accept));
	}
	button_list.push(("終了", gtk::ResponseType::Cancel));
	let dialog = gtk::MessageDialog::new(
		None::<&gtk::Window>,
		gtk::DialogFlags::MODAL,
		gtk::MessageType::Error,
		gtk::ButtonsType::None,
		message,
	);
	for (label, response) in button_list {
		dialog.add_button(label, response);
	}
	let response = dialog.run();
	dialog.close();
	response == gtk::ResponseType::Accept
}

fn restart_self() -> ! {
	let exe = std::env::current_exe().expect("exe");
	let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
	#[cfg(unix)]
	{
		use std::os::unix::process::CommandExt;
		let error = std::process::Command::new(exe).args(&args).exec();
		eprintln!("再起動に失敗: {}", error);
		std::process::exit(1);
	}
	#[cfg(not(unix))]
	{
		//Windowsにはexecが無いので、子プロセスを起動して自プロセスを終える
		match std::process::Command::new(exe).args(&args).spawn() {
			Ok(_) => std::process::exit(0),
			Err(error) => {
				eprintln!("再起動に失敗: {}", error);
				std::process::exit(1);
			}
		}
	}
}

//成果物に同梱したGTK実行時データ(スキーマ・pixbufローダー・IMモジュール・
//アイコン)を、ビルド環境のprefix(MSYS2/Homebrew)が無い実行環境でも
//使えるよう、gtk::initの前に環境変数で向き先を教える。
//既に環境変数が設定されている場合はそちらを優先する
fn setup_bundled_runtime(config: &Config) {
	let exe = match std::env::current_exe() {
		Ok(exe) => exe,
		Err(_) => return,
	};
	let exe_dir = match exe.parent() {
		Some(dir) => dir.to_path_buf(),
		None => return,
	};
	//通常は実行ファイル横、macOSの.app形式ではContents/Resources配下
	let root_list = [exe_dir.clone(), exe_dir.join("..").join("Resources")];
	let root = match root_list
		.iter()
		.find(|root| root.join("share").join("glib-2.0").is_dir())
	{
		Some(root) => root.clone(),
		None => return,
	};
	let set_if_unset = |name: &str, value: &std::path::Path| {
		if std::env::var_os(name).is_none() && value.exists() {
			std::env::set_var(name, value);
		}
	};
	set_if_unset(
		"GSETTINGS_SCHEMA_DIR",
		&root.join("share").join("glib-2.0").join("schemas"),
	);
	set_if_unset("GTK_PATH", &root.join("lib").join("gtk-3.0"));
	//macOSでは同梱のquartz IMモジュールでOS標準IMEへ橋渡しする。
	//ロケール判定任せだと選ばれない環境があり得るため、
	//未設定なら明示する (利用者が設定済みならそちらを優先)
	#[cfg(target_os = "macos")]
	if std::env::var_os("GTK_IM_MODULE").is_none()
		&& root
			.join("lib")
			.join("gtk-3.0")
			.join("3.0.0")
			.join("immodules")
			.join("im-quartz.so")
			.is_file()
		&& root
			.join("lib")
			.join("gtk-3.0")
			.join("3.0.0")
			.join("immodules.cache")
			.is_file()
	{
		std::env::set_var("GTK_IM_MODULE", "quartz");
	}
	set_if_unset(
		"GIO_EXTRA_MODULES",
		&root.join("lib").join("gio").join("modules"),
	);
	//アイコン・テーマ探索用に同梱shareを先頭へ足す
	let share = root.join("share");
	if share.is_dir() {
		let separator = if cfg!(windows) { ";" } else { ":" };
		let value = match std::env::var("XDG_DATA_DIRS") {
			Ok(current) if current.is_empty() == false => {
				format!("{}{}{}", share.display(), separator, current)
			}
			_ => share.display().to_string(),
		};
		std::env::set_var("XDG_DATA_DIRS", value);
	}
	//loaders.cache / immodules.cacheはモジュールの絶対パスを持つため、
	//同梱テンプレートの@EXE_DIR@を実際の配置先へ置き換えて使う
	let cache_list = [
		(
			root.join("lib")
				.join("gdk-pixbuf-2.0")
				.join("2.10.0")
				.join("loaders.cache"),
			config.config_dir.join("gdk-pixbuf-loaders.cache"),
			"GDK_PIXBUF_MODULE_FILE",
		),
		(
			root.join("lib")
				.join("gtk-3.0")
				.join("3.0.0")
				.join("immodules.cache"),
			config.config_dir.join("gtk-immodules.cache"),
			"GTK_IM_MODULE_FILE",
		),
	];
	for (template, generated, env_name) in cache_list {
		if std::env::var_os(env_name).is_some() || template.is_file() == false {
			continue;
		}
		if let Ok(text) = std::fs::read_to_string(&template) {
			//キャッシュ内のパスはWindowsでもスラッシュ区切りで通る
			let root_text = root.display().to_string().replace('\\', "/");
			let text = text.replace("@EXE_DIR@", &root_text);
			if std::fs::write(&generated, text).is_ok() {
				std::env::set_var(env_name, &generated);
			}
		}
	}
}

fn main() {
	let config = Config::load();
	let config_dir_error = std::fs::create_dir_all(&config.config_dir).err();
	{
		//WindowsのACL設定は未対応
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			let _ = std::fs::set_permissions(
				&config.config_dir,
				std::fs::Permissions::from_mode(0o700),
			);
		}
	}
	setup_bundled_runtime(&config);
	gtk::init().expect("GTK初期化に失敗");
	if let Some(error) = config_dir_error {
		startup_dialog(
			&format!(
				"エラーが発生しました。\n▼詳細\n設定ディレクトリを作成できませんでした: {} ({})",
				config.config_dir.display(),
				error
			),
			None,
		);
		return;
	}
	//TPM無し警告(初回のみ)
	if net::tpm_device().is_none() {
		let marker = config.config_dir.join("NO_TPM");
		if marker.exists() == false {
			let dialog = gtk::MessageDialog::new(
				None::<&gtk::Window>,
				gtk::DialogFlags::MODAL,
				gtk::MessageType::Warning,
				gtk::ButtonsType::Ok,
				"TPMがないので機密情報が平文で保存されます",
			);
			dialog.run();
			dialog.close();
			let _ = std::fs::write(&marker, b"");
		}
	}
	let token_path = config.config_dir.join("TOKEN");
	if token_path.exists() == false {
		//RuAuth
		let wait_window = gtk::Window::new(gtk::WindowType::Toplevel);
		wait_window.set_title("認証");
		wait_window.add(&gtk::Label::new(Some(
			"ブラウザで認証を承認してください…",
		)));
		wait_window.show_all();
		while gtk::events_pending() {
			gtk::main_iteration();
		}
		match net::ruauth(&config) {
			Ok((seed, fingerprint)) => {
				if net::token_save(&config, &seed) == false {
					startup_dialog("TOKENの保存に失敗しました", None);
					return;
				}
				let _ = std::fs::write(config.config_dir.join("FINGERPRINT"), &fingerprint);
				restart_self();
			}
			Err(detail) => {
				wait_window.close();
				if startup_dialog(
					&format!("エラーが発生しました。\n▼詳細\n{}", detail),
					Some("再試行"),
				) {
					restart_self();
				}
				return;
			}
		}
	}
	let seed = match net::token_load(&config) {
		Some(seed) => seed,
		None => {
			if startup_dialog(
				"エラーが発生しました。\n▼詳細\nTOKENを読み込めませんでした",
				Some("再認証する"),
			) {
				let _ = std::fs::remove_file(config.config_dir.join("TOKEN"));
				let _ = std::fs::remove_file(config.config_dir.join("FINGERPRINT"));
				restart_self();
			}
			return;
		}
	};
	let fingerprint = match std::fs::read_to_string(config.config_dir.join("FINGERPRINT")) {
		Ok(text) if text.trim().is_empty() == false => text.trim().to_string(),
		_ => {
			eprintln!("FINGERPRINTがありません");
			return;
		}
	};
	let auth = Auth { seed, fingerprint };

	//待機表示しつつ認証確認とストリーミング接続
	let wait_window = gtk::Window::new(gtk::WindowType::Toplevel);
	wait_window.set_title("チャットクライアント");
	wait_window.add(&gtk::Label::new(Some("接続しています…")));
	wait_window.show_all();
	while gtk::events_pending() {
		gtk::main_iteration();
	}
	let self_root = match net::signed_api(&auth, &config.account_url, "GET", "/api/session/self", None)
	{
		Ok(root) => root,
		Err(detail) => {
			wait_window.close();
			if startup_dialog(
				&format!(
					"アカウントの認証確認に失敗しました。TOKENが無効な可能性があります\n▼詳細\n{}",
					detail
				),
				Some("再試行"),
			) {
				restart_self();
			}
			return;
		}
	};
	let user_dict = self_root.get("USER").cloned().unwrap_or(self_root.clone());
	let self_user_id = value_i64(user_dict.get("ID"))
		.or_else(|| value_i64(self_root.get("ID")))
		.unwrap_or(0);
	let self_display_name = value_text(user_dict.get("NAME"))
		.or_else(|| value_text(self_root.get("NAME")))
		.unwrap_or_default();
	let first_stream = match net::stream_first_connect(&config, &auth) {
		Ok(stream) => stream,
		Err(detail) => {
			wait_window.close();
			if startup_dialog(
				&format!("エラーが発生しました。\n▼詳細\n{}", detail),
				Some("再試行"),
			) {
				restart_self();
			}
			return;
		}
	};
	wait_window.close();

	build_ui_and_run(config, auth, self_user_id, self_display_name, first_stream);
}

fn build_ui_and_run(
	config: Config,
	auth: Auth,
	self_user_id: i64,
	self_display_name: String,
	first_stream: net::StreamKind,
) {
	//CSS
	let css = gtk::CssProvider::new();
	let _ = css.load_from_data(
		b"* { font-family: \"UDEV Gothic\", monospace; }\n\
		#group-icon { border-radius: 999px; border: 2px solid transparent; background: #ADD8E6; color: #000; font-weight: bold; }\n\
		#group-icon-selected { border-radius: 999px; border: 2px solid #333; background: #ADD8E6; color: #000; font-weight: bold; }\n\
		#group-bar { background: #F5F5F5; border-bottom: 1px solid #DDD; }\n\
		#chat-title { font-weight: bold; font-size: 14pt; }\n\
		#left-header { background: #F5F5F5; border-bottom: 1px solid #DDD; }\n\
		#left-list row:selected { background: #BFE3F2; color: #000; box-shadow: inset 4px 0 #1E88C7; }\n\
		#left-list row:selected label { color: #000; font-weight: bold; }\n\
		#message-row-editing { background: #FFF8DC; }\n",
	);
	if let Some(screen) = gdk::Screen::default() {
		gtk::StyleContext::add_provider_for_screen(
			&screen,
			&css,
			gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
		);
	}

	let window = gtk::Window::new(gtk::WindowType::Toplevel);
	window.set_title("チャットクライアント");
	window.set_default_size(1100, 700);
	if let Some(icon) = load_app_icon() {
		window.set_icon(Some(&icon));
	}
	window.connect_delete_event(|_, _| {
		gtk::main_quit();
		glib::Propagation::Proceed
	});

	let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
	window.add(&vbox);

	//上バー
	let top_bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
	top_bar.set_widget_name("group-bar");
	let bar_scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
	bar_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
	let group_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
	group_bar.set_margin_start(8);
	group_bar.set_margin_end(8);
	group_bar.set_margin_top(6);
	group_bar.set_margin_bottom(6);
	bar_scroll.add(&group_bar);
	top_bar.pack_start(&bar_scroll, true, true, 0);
	top_bar.pack_start(
		&gtk::Separator::new(gtk::Orientation::Vertical),
		false,
		false,
		4,
	);
	let self_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
	let self_icon = gtk::Image::new();
	let self_name = gtk::Label::new(Some(&self_display_name));
	let settings_button = gtk::Button::with_label("⚙");
	self_box.pack_start(&self_icon, false, false, 0);
	self_box.pack_start(&self_name, false, false, 0);
	self_box.pack_start(&settings_button, false, false, 0);
	self_box.set_margin_end(8);
	top_bar.pack_start(&self_box, false, false, 0);
	vbox.pack_start(&top_bar, false, false, 0);

	//下:左一覧+右ペイン
	let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
	paned.set_position(280);
	vbox.pack_start(&paned, true, true, 0);

	let left_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
	let left_header_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
	left_header_box.set_widget_name("left-header");
	let left_header = gtk::Label::new(Some("ホーム"));
	left_header.set_halign(gtk::Align::Start);
	left_header.set_ellipsize(pango::EllipsizeMode::End);
	left_header.set_margin_start(8);
	let left_menu_button = gtk::Button::with_label("☰");
	left_menu_button.set_tooltip_text(Some("グループメニュー"));
	left_header_box.pack_start(&left_header, true, true, 0);
	left_header_box.pack_start(&left_menu_button, false, false, 0);
	left_box.pack_start(&left_header_box, false, false, 0);
	let left_scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
	left_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
	let left_list = gtk::ListBox::new();
	left_list.set_widget_name("left-list");
	left_scroll.add(&left_list);
	left_box.pack_start(&left_scroll, true, true, 0);
	paned.pack1(&left_box, false, false);

	let right_stack = gtk::Stack::new();
	//ホームペイン(DMを開く)
	let home_pane = gtk::Box::new(gtk::Orientation::Vertical, 12);
	let home_dm_label = gtk::Label::new(Some("DMを開く"));
	let home_dm_hint = gtk::Label::new(Some("相手のユーザーIDを入力してください"));
	let home_dm_hbox = gtk::Box::new(gtk::Orientation::Horizontal, 4);
	let home_dm_entry = gtk::Entry::new();
	let home_dm_button = gtk::Button::with_label("DMを開く");
	home_dm_hbox.pack_start(&home_dm_entry, true, true, 0);
	home_dm_hbox.pack_start(&home_dm_button, false, false, 0);
	home_dm_hbox.set_margin_start(24);
	home_dm_hbox.set_margin_end(24);
	home_pane.pack_start(&home_dm_label, false, false, 0);
	home_pane.pack_start(&home_dm_hint, false, false, 0);
	home_pane.pack_start(&home_dm_hbox, false, false, 0);
	home_pane.set_valign(gtk::Align::Center);
	right_stack.add_named(&home_pane, "home");
	//空ペイン
	let empty_pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
	right_stack.add_named(&empty_pane, "empty");
	//チャットペイン
	let chat_pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
	let chat_header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
	let chat_title = gtk::Label::new(Some(""));
	chat_title.set_widget_name("chat-title");
	chat_title.set_halign(gtk::Align::Start);
	chat_title.set_valign(gtk::Align::Center);
	chat_title.set_ellipsize(pango::EllipsizeMode::End);
	chat_title.set_max_width_chars(24);
	chat_title.set_margin_start(14);
	chat_title.set_margin_top(6);
	chat_title.set_margin_bottom(6);
	chat_header.pack_start(&chat_title, false, false, 0);
	//グループ部屋のときだけ部屋名の横にメンバーアイコンを並べる。
	//人数が多いときは横スクロールで見る
	let member_icon_scroll =
		gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
	member_icon_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
	member_icon_scroll.set_valign(gtk::Align::Center);
	let member_icon_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
	member_icon_box.set_margin_top(4);
	member_icon_box.set_margin_bottom(4);
	member_icon_box.set_margin_end(8);
	member_icon_scroll.add(&member_icon_box);
	chat_header.pack_start(&member_icon_scroll, true, true, 0);
	chat_pane.pack_start(&chat_header, false, false, 0);
	chat_pane.pack_start(
		&gtk::Separator::new(gtk::Orientation::Horizontal),
		false,
		false,
		0,
	);
	let msg_scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
	msg_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
	let msg_list = gtk::ListBox::new();
	msg_list.set_selection_mode(gtk::SelectionMode::None);
	msg_scroll.add(&msg_list);
	chat_pane.pack_start(&msg_scroll, true, true, 0);
	let entry_hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
	entry_hbox.set_margin_start(8);
	entry_hbox.set_margin_end(8);
	entry_hbox.set_margin_top(6);
	entry_hbox.set_margin_bottom(6);
	let plus_button = gtk::Button::with_label("+");
	let entry = gtk::Entry::new();
	let send_button = gtk::Button::with_label("送信");
	entry_hbox.pack_start(&plus_button, false, false, 0);
	entry_hbox.pack_start(&entry, true, true, 0);
	entry_hbox.pack_start(&send_button, false, false, 0);
	chat_pane.pack_start(&entry_hbox, false, false, 0);
	right_stack.add_named(&chat_pane, "chat");
	right_stack.set_visible_child_name("home");
	paned.pack2(&right_stack, true, false);

	let (job_sender, job_receiver) = channel::<Job>();
	let (stream_sender, stream_receiver) = channel::<StreamMessage>();

	let app: SharedApp = Rc::new(RefCell::new(App {
		config: config.clone(),
		auth: auth.clone(),
		window: window.clone(),
		group_bar,
		left_list: left_list.clone(),
		left_header,
		left_menu_button: left_menu_button.clone(),
		chat_title,
		member_icon_scroll,
		member_icon_box,
		msg_list,
		msg_scroll: msg_scroll.clone(),
		right_stack,
		entry: entry.clone(),
		send_button: send_button.clone(),
		self_icon,
		self_name,
		home_dm_entry: home_dm_entry.clone(),
		dm_list_data: Vec::new(),
		group_list_data: Vec::new(),
		room_list_data: Vec::new(),
		group_user_list_data: Vec::new(),
		group_user_loading: false,
		group_user_fetch_serial: 0,
		pending_user_status: HashMap::new(),
		current_is_home: true,
		current_group_id: 0,
		current_room_id: None,
		current_room_title: String::new(),
		rows: Vec::new(),
		oldest_message_id: None,
		loading: false,
		loading_initial: false,
		no_older: false,
		room_generation: 0,
		self_user_id,
		self_display_name,
		unread: HashMap::new(),
		deleted_id_set: Vec::new(),
		pending_event_list: Vec::new(),
		pending_update: HashMap::new(),
		fetching_id_set: HashSet::new(),
		dummy_list: Vec::new(),
		dummy_token_next: 1,
		queued_edit_list: Vec::new(),
		editing_active: false,
		editing_dummy_token: 0,
		editing_message_id: 0,
		editing_original_text: String::new(),
		editing_saved_draft: String::new(),
		profile_map: HashMap::new(),
		left_rebuilding: Rc::new(Cell::new(false)),
		pending_scroll_restore: Rc::new(Cell::new(None)),
		inserting_older: false,
		modal_depth: Rc::new(Cell::new(0)),
		selection_label_press: Rc::new(Cell::new((0, 0, 0))),
		job_sender,
	}));

	//シグナル接続
	//他の場所をクリックしたら文字選択を解除する。
	//選択可能ラベル自身のクリックは素通しする(ダブルクリックの単語選択や
	//トリプルクリックの行選択はbutton-pressの時点で決まるので、ここで消すと
	//選択できなくなる。クリック先判定はmake_label_selectable側の記録を使う)
	let app_clear_selection = app.clone();
	window.connect_button_press_event(move |_, event| {
		if let Ok(borrowed) = app_clear_selection.try_borrow() {
			let (root_x, root_y) = event.root_coords().unwrap_or((0.0, 0.0));
			let press = (event.time(), root_x as i32, root_y as i32);
			if borrowed.selection_label_press.get() != press {
				for row in &borrowed.rows {
					for label in [&row.separator, &row.head, &row.body] {
						clear_label_selection(label);
					}
				}
			}
		}
		glib::Propagation::Proceed
	});
	let app_send = app.clone();
	send_button.connect_clicked(move |_| on_send(&app_send));
	let app_entry = app.clone();
	entry.connect_activate(move |_| on_send(&app_entry));
	let app_key = app.clone();
	entry.connect_key_press_event(move |_, event| {
		on_entry_key_press(&app_key, event.keyval())
	});
	let app_plus = app.clone();
	plus_button.connect_clicked(move |button| show_create_menu(&app_plus, button));
	let app_left_menu = app.clone();
	left_menu_button.connect_clicked(move |button| {
		show_left_header_menu(&app_left_menu, button)
	});
	let app_settings = app.clone();
	settings_button.connect_clicked(move |_| show_settings(&app_settings));
	let app_left = app.clone();
	let left_rebuilding = app.borrow().left_rebuilding.clone();
	left_list.connect_row_selected(move |_, row| {
		if left_rebuilding.get() {
			return;
		}
		if let Some(row) = row {
			let (room_id, title) = unsafe {
				(
					row.data::<i64>("room-id").map(|p| *p.as_ref()),
					row.data::<String>("title")
						.map(|p| p.as_ref().clone()),
				)
			};
			if let (Some(room_id), Some(title)) = (room_id, title) {
				if app_left.borrow().current_room_id != Some(room_id) {
					//ボタン押下処理中に選択行を破棄するとGTK内部が
					//解放済み行を触ってcritical/セグフォになるためidleへ逃がす
					let app_left = app_left.clone();
					glib::idle_add_local_once(move || {
						open_room(&app_left, room_id, &title);
					});
				}
			}
		}
	});
	let app_dm_open = app.clone();
	home_dm_button.connect_clicked(move |_| open_dm_by_uid(&app_dm_open));
	let app_dm_entry = app.clone();
	home_dm_entry.connect_activate(move |_| open_dm_by_uid(&app_dm_entry));
	//過去履歴を上へ挿入したら、増えた高さの分だけスクロール位置をずらして
	//見ている場所が飛ばないようにする
	{
		let pending = app.borrow().pending_scroll_restore.clone();
		let msg_scroll = msg_scroll.clone();
		app.borrow().msg_list.connect_size_allocate(move |_, _| {
			if let Some((old_upper, old_value)) = pending.take() {
				let adjustment = msg_scroll.vadjustment();
				adjustment.set_value(old_value + (adjustment.upper() - old_upper));
			}
		});
	}
	//上端近くで過去履歴を読む
	let app_scroll = app.clone();
	{ let adjustment = msg_scroll.vadjustment();
		adjustment.connect_value_changed(move |adjustment| {
			if adjustment.value() < 80.0 {
				let should_load = {
					let borrowed = app_scroll.borrow();
					borrowed.loading == false
						&& borrowed.no_older == false
						&& borrowed.oldest_message_id.is_some()
						&& borrowed.current_room_id.is_some()
				};
				if should_load {
					load_history(&app_scroll, false);
				}
			}
		});
	}

	//ストリーミングスレッド
	std::thread::spawn(move || {
		net::stream_thread(config, auth, first_stream, stream_sender);
	});

	//相対時刻(n秒前)をリアルタイム更新する。変わった見出しだけ書き換えるので
	//行が多くても再描画は最小限で済む
	let app_clock = app.clone();
	glib::timeout_add_local(Duration::from_secs(1), move || {
		if let Ok(borrowed) = app_clock.try_borrow() {
			let now = now_epoch();
			for row in &borrowed.rows {
				if row.dummy_token == 0 && row.edit_pending == false {
					let head = message_head_text(
						&borrowed.display_name(row.user_id),
						&row.create_at,
						now,
					);
					if row.head.text().as_str() != head
						&& row.head.selection_bounds().is_none()
					{
						row.head.set_text(&head);
					}
				}
			}
		}
		glib::ControlFlow::Continue
	});

	//ジョブ・ストリームのポーリング
	//モーダル表示中はdialog.run()の入れ子ループでこのタイマーが発火する。
	//その間に処理するとborrow保持中のAppをborrow_mutして落ちるので、
	//閉じるまで受信せず溜めておく
	let app_poll = app.clone();
	let modal_depth = app.borrow().modal_depth.clone();
	glib::timeout_add_local(Duration::from_millis(50), move || {
		if modal_depth.get() > 0 {
			return glib::ControlFlow::Continue;
		}
		while let Ok(job) = job_receiver.try_recv() {
			handle_job(&app_poll, job);
		}
		while let Ok(message) = stream_receiver.try_recv() {
			match message {
				StreamMessage::Event(frame) => handle_stream_event(&app_poll, &frame),
				StreamMessage::Reconnected => {
					refresh_dm_list(&app_poll);
					refresh_group_list(&app_poll);
					//切断中に変わったオンライン状態を取り直して同期する
					let current_group_id = {
						let borrowed = app_poll.borrow();
						if borrowed.current_is_home {
							None
						} else {
							Some(borrowed.current_group_id)
						}
					};
					if let Some(group_id) = current_group_id {
						refresh_group_user_list(&app_poll, group_id);
					}
					if app_poll.borrow().current_room_id.is_some() {
						//切断中の新着を取り直す(oldestは表示中のまま保持する)
						load_history(&app_poll, true);
					}
				}
				StreamMessage::AuthDenied => {
					show_error(
						&app_poll.borrow(),
						"ストリーミング認証が拒否されました。再接続を止めます",
					);
				}
			}
		}
		glib::ControlFlow::Continue
	});

	{
		let mut borrowed = app.borrow_mut();
		borrowed.ensure_profile(self_user_id);
		borrowed.rebuild_left_list();
		borrowed.rebuild_member_icons();
		borrowed.rebuild_group_bar(&app);
	}
	refresh_dm_list(&app);
	refresh_group_list(&app);
	window.show_all();
	//show_allでホームでもメンバーアイコン列とグループメニューが出てしまうので、表示後に隠し直す
	app.borrow().rebuild_member_icons();
	app.borrow().rebuild_left_list();
	gtk::main();
}

fn open_dm_by_uid(app: &SharedApp) {
	let uid = app.borrow().home_dm_entry.text().to_string();
	if uid.trim().is_empty() {
		return;
	}
	spawn_job(app, move |config, auth| {
		let lookup_path = format!("/api/lookup/user?uid={}", net::uri_escape(uid.trim()));
		let root = match net::unsigned_api(&config.account_url, "GET", &lookup_path, None) {
			Ok(root) => root,
			Err(detail) => return Job::DmOpen(Err(detail)),
		};
		let user_id = root
			.get("ID")
			.and_then(|id_dict| value_i64(id_dict.get("ID")));
		match user_id {
			Some(user_id) => Job::DmOpen(chat_api(
				config,
				auth,
				"POST",
				"/api/dm",
				Some(net::dict_of(vec![("USER_ID", Value::I64(user_id))])),
			)),
			None => Job::DmOpen(Err("ユーザーが見つかりませんでした".to_string())),
		}
	});
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parse_create_at_iso_offset() {
		let parsed = parse_create_at("2026-12-14T11:40:07+09:00").unwrap();
		assert_eq!(parsed, (2026, 12, 14, 11, 40, 7, 1797216007));
	}

	#[test]
	fn parse_create_at_variants() {
		//Z・小数秒・空白区切り・オフセット無し(JST扱い)
		assert_eq!(
			parse_create_at("2026-12-14T02:40:07Z").unwrap().6,
			1797216007
		);
		assert_eq!(
			parse_create_at("2026-12-14T11:40:07.123+09:00").unwrap().6,
			1797216007
		);
		assert_eq!(
			parse_create_at("2026-12-14 11:40:07").unwrap().6,
			1797216007
		);
		assert!(parse_create_at("").is_none());
		assert!(parse_create_at("2026/12/14 11:40:07").is_none());
		assert!(parse_create_at("2026-13-14T11:40:07+09:00").is_none());
	}

	#[test]
	fn relative_time_units() {
		let base = 1797216007;
		assert_eq!(relative_time_text(base, base), "0秒前");
		assert_eq!(relative_time_text(base, base + 59), "59秒前");
		assert_eq!(relative_time_text(base, base + 60), "1分前");
		assert_eq!(relative_time_text(base, base + 3599), "59分前");
		assert_eq!(relative_time_text(base, base + 3600), "1時間前");
		assert_eq!(relative_time_text(base, base + 86399), "23時間前");
		assert_eq!(relative_time_text(base, base + 86400), "1日前");
		assert_eq!(relative_time_text(base, base + 86400 * 29), "29日前");
		assert_eq!(relative_time_text(base, base + 86400 * 30), "1ヶ月前");
		assert_eq!(relative_time_text(base, base + 86400 * 364), "12ヶ月前");
		assert_eq!(relative_time_text(base, base + 86400 * 365), "1年前");
		assert_eq!(relative_time_text(base, base + 86400 * 365 * 3), "3年前");
		//未来は0秒前で止める
		assert_eq!(relative_time_text(base, base - 100), "0秒前");
	}

	#[test]
	fn head_text_format() {
		assert_eq!(
			message_head_text("るみ", "2026-12-14T11:40:07+09:00", 1797216007 + 65),
			"るみ 2026年12月14日 11時40分07秒 (1分前)"
		);
		assert_eq!(message_head_text("るみ", "", 0), "るみ");
	}

	#[test]
	fn jst_date_text_round_trip() {
		assert_eq!(jst_date_text(1797216007), "2026年12月14日");
		//JST 2027-01-01 00:00:00 = UTC 2026-12-31 15:00:00
		assert_eq!(jst_date_text(1798729200), "2027年01月01日");
		assert_eq!(
			row_date_text("2027-12-25T00:00:01+09:00", 0),
			"2027年12月25日"
		);
		assert_eq!(row_date_text("", 0), "");
	}

	#[test]
	fn group_user_list_parse() {
		let root = net::dict_of(vec![
			(
				"USER_ID",
				Value::Array(vec![Value::I64(10), Value::I64(20)]),
			),
			(
				"USER",
				Value::Array(vec![
					net::dict_of(vec![
						("USER_ID", Value::I64(10)),
						("IS_ONLINE", Value::Bool(true)),
					]),
					net::dict_of(vec![
						("USER_ID", Value::I64(20)),
						("IS_ONLINE", Value::Bool(false)),
					]),
					//重複は最初のものを残す
					net::dict_of(vec![
						("USER_ID", Value::I64(10)),
						("IS_ONLINE", Value::Bool(false)),
					]),
				]),
			),
		]);
		assert_eq!(
			parse_group_user_list(&root),
			vec![
				GroupUserEntry {
					user_id: 10,
					is_online: true,
				},
				GroupUserEntry {
					user_id: 20,
					is_online: false,
				},
			]
		);

		//USERが無い古い応答はUSER_ID配列をオフライン扱いで読む
		let old_root = net::dict_of(vec![(
			"USER_ID",
			Value::Array(vec![Value::I64(30), Value::I32(40)]),
		)]);
		assert_eq!(
			parse_group_user_list(&old_root),
			vec![
				GroupUserEntry {
					user_id: 30,
					is_online: false,
				},
				GroupUserEntry {
					user_id: 40,
					is_online: false,
				},
			]
		);
	}

	#[test]
	fn user_status_event_parse_and_apply() {
		let frame = net::dict_of(vec![
			("TYPE", Value::String("EVENT".to_string())),
			("EVENT", Value::String("USER_STATUS".to_string())),
			(
				"GROUP",
				net::dict_of(vec![("ID", Value::I64(100))]),
			),
			(
				"USER",
				net::dict_of(vec![
					("ID", Value::I64(10)),
					("IS_ONLINE", Value::Bool(false)),
				]),
			),
		]);
		assert_eq!(parse_user_status_event(&frame), Some((100, 10, false)));
		assert_eq!(
			parse_user_status_event(&net::dict_of(vec![])),
			None
		);

		let mut user_list = vec![GroupUserEntry {
			user_id: 10,
			is_online: true,
		}];
		apply_user_status(&mut user_list, 10, false);
		apply_user_status(&mut user_list, 20, true);
		assert_eq!(
			user_list,
			vec![
				GroupUserEntry {
					user_id: 10,
					is_online: false,
				},
				GroupUserEntry {
					user_id: 20,
					is_online: true,
				},
			]
		);
	}
}
