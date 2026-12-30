//るみチャットクライアント(Rust+GTK4、libadwaitaは使わない)
//C版chat-client.cの移植。機能はREADME参照
//真偽値の否定は!ではなく==falseと書く作法のため、clippyのbool_comparisonだけ許可する
#![allow(clippy::bool_comparison)]
//Windowsでダブルクリック起動したときにコンソール窓を出さない
#![cfg_attr(windows, windows_subsystem = "windows")]
mod db;
mod emoji;
mod mention;
mod plate;
mod net;
mod rsdf;

use gdk::prelude::GdkCairoContextExt;
use gtk::prelude::*;
use glib::translate::{FromGlib, IntoGlib};
use gtk::{cairo, gdk, gdk_pixbuf, glib, pango};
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

//---------- 設定 ----------
//送信キー(CtrlはmacOSでは⌘キーとして扱い、表記も⌘にする)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendKey {
	Enter,
	CtrlEnter,
}

//改行キー
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewlineKey {
	ShiftEnter,
	Enter,
	CtrlEnter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Settings {
	send_key: SendKey,
	newline_key: NewlineKey,
}

impl Default for Settings {
	fn default() -> Settings {
		Settings {
			send_key: SendKey::Enter,
			newline_key: NewlineKey::ShiftEnter,
		}
	}
}

impl Settings {
	//SETTINGテーブル(NAME/VALUE)から読む。DBに無ければ旧SETTINGS
	//ファイルから移行する。未知の値は既定値に倒す
	fn load(db: &db::Db, config_dir: &std::path::Path) -> Settings {
		let send_key = db.setting_get("send_key");
		let newline_key = db.setting_get("newline_key");
		if send_key.is_none() && newline_key.is_none() {
			if let Ok(text) = std::fs::read_to_string(config_dir.join("SETTINGS")) {
				let settings = Settings::parse(&text);
				settings.save(db);
				return settings;
			}
			return Settings::default();
		}
		let mut text = String::new();
		if let Some(value) = send_key {
			text.push_str(&format!("send_key={}\n", value));
		}
		if let Some(value) = newline_key {
			text.push_str(&format!("newline_key={}\n", value));
		}
		Settings::parse(&text)
	}

	fn parse(text: &str) -> Settings {
		let mut settings = Settings::default();
		for line in text.lines() {
			let (key, value) = match line.split_once('=') {
				Some(pair) => pair,
				None => continue,
			};
			match (key.trim(), value.trim()) {
				("send_key", "enter") => settings.send_key = SendKey::Enter,
				("send_key", "ctrl_enter") => settings.send_key = SendKey::CtrlEnter,
				("newline_key", "shift_enter") => {
					settings.newline_key = NewlineKey::ShiftEnter
				}
				("newline_key", "enter") => settings.newline_key = NewlineKey::Enter,
				("newline_key", "ctrl_enter") => {
					settings.newline_key = NewlineKey::CtrlEnter
				}
				_ => {}
			}
		}
		//競合したまま保存されていた場合は送信を優先し、改行を既定へ戻す
		if settings.has_conflict() {
			settings.newline_key = NewlineKey::ShiftEnter;
		}
		settings
	}

	fn serialize(&self) -> String {
		let send_key = match self.send_key {
			SendKey::Enter => "enter",
			SendKey::CtrlEnter => "ctrl_enter",
		};
		let newline_key = match self.newline_key {
			NewlineKey::ShiftEnter => "shift_enter",
			NewlineKey::Enter => "enter",
			NewlineKey::CtrlEnter => "ctrl_enter",
		};
		format!("send_key={}\nnewline_key={}\n", send_key, newline_key)
	}

	//SETTINGテーブルへNAME/VALUEで保存する
	fn save(&self, db: &db::Db) -> bool {
		let mut ok = true;
		for line in self.serialize().lines() {
			if let Some((name, value)) = line.split_once('=') {
				ok = db.setting_set(name, value) && ok;
			}
		}
		ok
	}

	fn has_conflict(&self) -> bool {
		matches!(
			(self.send_key, self.newline_key),
			(SendKey::Enter, NewlineKey::Enter)
				| (SendKey::CtrlEnter, NewlineKey::CtrlEnter)
		)
	}

	//送信キーを変える。改行キーと競合する場合は改行側をShift+Enterへずらし、
	//どちらの操作も効く状態を保つ
	fn with_send_key(&self, send_key: SendKey) -> Settings {
		let mut settings = *self;
		settings.send_key = send_key;
		if settings.has_conflict() {
			settings.newline_key = NewlineKey::ShiftEnter;
		}
		settings
	}

	//改行キーを変える。送信キーと競合する場合は送信側をもう一方へずらす
	fn with_newline_key(&self, newline_key: NewlineKey) -> Settings {
		let mut settings = *self;
		settings.newline_key = newline_key;
		if settings.has_conflict() {
			settings.send_key = match settings.send_key {
				SendKey::Enter => SendKey::CtrlEnter,
				SendKey::CtrlEnter => SendKey::Enter,
			};
		}
		settings
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryKeyAction {
	Send,
	Newline,
	Proceed,
}

//Enter系キーの振り分け。primaryはCtrlキー(macOSでは⌘キー)。
//Shift+Ctrl+Enterのような未定義の組み合わせはTextViewの既定処理へ素通しする
fn entry_key_action(settings: Settings, shift: bool, primary: bool) -> EntryKeyAction {
	let is_send = match (shift, primary) {
		(false, false) => settings.send_key == SendKey::Enter,
		(false, true) => settings.send_key == SendKey::CtrlEnter,
		_ => false,
	};
	if is_send {
		return EntryKeyAction::Send;
	}
	let is_newline = match (shift, primary) {
		(true, false) => settings.newline_key == NewlineKey::ShiftEnter,
		(false, false) => settings.newline_key == NewlineKey::Enter,
		(false, true) => settings.newline_key == NewlineKey::CtrlEnter,
		(true, true) => false,
	};
	if is_newline {
		return EntryKeyAction::Newline;
	}
	EntryKeyAction::Proceed
}

//プルダウンの表記。macOSではCtrl=⌘、Enter=↵、Shift=⇧
#[cfg(target_os = "macos")]
fn send_key_label_list() -> [&'static str; 2] {
	["↵で送信", "⌘+↵で送信"]
}

#[cfg(not(target_os = "macos"))]
fn send_key_label_list() -> [&'static str; 2] {
	["Enterで送信", "Ctrl+Enterで送信"]
}

#[cfg(target_os = "macos")]
fn newline_key_label_list() -> [&'static str; 3] {
	["⇧+↵で改行", "↵で改行", "⌘+↵で改行"]
}

#[cfg(not(target_os = "macos"))]
fn newline_key_label_list() -> [&'static str; 3] {
	["Shift+Enterで改行", "Enterで改行", "Ctrl+Enterで改行"]
}

fn send_key_index(send_key: SendKey) -> u32 {
	match send_key {
		SendKey::Enter => 0,
		SendKey::CtrlEnter => 1,
	}
}

fn send_key_from_index(index: u32) -> SendKey {
	match index {
		1 => SendKey::CtrlEnter,
		_ => SendKey::Enter,
	}
}

fn newline_key_index(newline_key: NewlineKey) -> u32 {
	match newline_key {
		NewlineKey::ShiftEnter => 0,
		NewlineKey::Enter => 1,
		NewlineKey::CtrlEnter => 2,
	}
}

fn newline_key_from_index(index: u32) -> NewlineKey {
	match index {
		1 => NewlineKey::Enter,
		2 => NewlineKey::CtrlEnter,
		_ => NewlineKey::ShiftEnter,
	}
}

enum FileImageData {
	//動画サムネPNG(小さい)だけバイト列で渡す
	Bytes(Vec<u8>),
	//GIFは一気にメモリへ読まず、ファイルからストリーミング再生する
	GifPath(std::path::PathBuf),
	//静止画も原本を一気にメモリへ読まず、パスだけ渡して
	//少しずつ読んで表示サイズへ縮小しながらデコードする
	ImagePath(std::path::PathBuf),
}

enum Job {
	DmList(ApiResult, Vec<AckEntry>),
	GroupList(ApiResult, Vec<(i64, Vec<AckEntry>)>),
	RoomList(i64, ApiResult, Vec<AckEntry>),
	AckUpdate(i64, ApiResult),
	GroupUserList(i64, u64, ApiResult),
	History(u64, i64, bool, ApiResult),
	MessageDetail(i64, ApiResult),
	Send(i64, Vec<std::path::PathBuf>, ApiResult),
	UploadProgress(i64, u64, u64),
	FileImage(i64, Option<FileImageData>),
	FileHead(i64, Option<Vec<u8>>),
	Edit(i64, i64, String, String, ApiResult),
	Delete(ApiResult),
	DmOpen(ApiResult),
	GroupCreate(ApiResult),
	RoomCreate(i64, ApiResult),
	Join(ApiResult),
	JoinRequestList(i64, ApiResult),
	JoinDecision(ApiResult),
	Profile(i64, Option<String>, Option<String>, Option<Vec<u8>>),
	EmojiImage(i64, Option<Vec<u8>>),
	EmojiAnimation(i64, Option<Vec<emoji::AnimFrame>>),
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

//ChatBE既読APIのACK1件分
#[derive(Clone)]
struct AckEntry {
	room_id: i64,
	unread_count: i64,
	mention_unread_count: i64,
}

fn parse_ack_entry(item: &Value) -> Option<AckEntry> {
	let room_id = value_i64(item.get("ROOM_ID"))?;
	Some(AckEntry {
		room_id,
		unread_count: value_i64(item.get("UNREAD_COUNT")).unwrap_or(0),
		mention_unread_count: value_i64(item.get("MENTION_UNREAD_COUNT")).unwrap_or(0),
	})
}

fn parse_ack_list(root: &Value) -> Vec<AckEntry> {
	let mut list = Vec::new();
	if let Some(array) = root.get("LIST").and_then(|v| v.as_array()) {
		for item in array {
			if let Some(entry) = parse_ack_entry(item) {
				list.push(entry);
			}
		}
	}
	list
}

//未読の緑丸。既読の部屋でも幅を保つため、場所だけ取る形で常に出す
fn make_unread_dot(is_unread: bool) -> gtk::Label {
	let dot = gtk::Label::new(None);
	dot.set_markup("<span foreground=\"#2EAD33\" size=\"8000\">●</span>");
	dot.set_valign(gtk::Align::Center);
	if is_unread == false {
		dot.set_opacity(0.0);
	}
	dot
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GroupUserEntry {
	user_id: i64,
	is_online: bool,
}

//メッセージの添付ファイル1件(FILEの要素)
#[derive(Clone)]
struct AttachFile {
	id: i64,
	number: i64,
	mimetype: String,
	url: String,
}

fn parse_attach_file_list(message: &Value) -> Vec<AttachFile> {
	let mut list = Vec::new();
	if let Some(array) = message.get("FILE").and_then(|value| value.as_array()) {
		for item in array {
			if let Some(id) = value_i64(item.get("ID")) {
				list.push(AttachFile {
					id,
					number: value_i64(item.get("NUMBER")).unwrap_or(0),
					mimetype: value_text(item.get("MIMETYPE"))
						.unwrap_or_else(|| "application/octet-stream".to_string()),
					url: value_text(item.get("URL")).unwrap_or_default(),
				});
			}
		}
	}
	list.sort_by_key(|file| file.number);
	list
}

//メッセージのメンション一覧(MENTION_LIST、ユーザー内部IDの配列)。
//古いサーバーで欠けている場合はNone(空一覧と区別し、既存行を消さないため)
fn parse_mention_id_list(message: &Value) -> Option<Vec<i64>> {
	let array = message.get("MENTION_LIST")?.as_array()?;
	let mut list = Vec::new();
	for item in array {
		if let Some(user_id) = item.as_i64() {
			if list.contains(&user_id) == false {
				list.push(user_id);
			}
		}
	}
	Some(list)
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
	body: gtk::TextView,
	body_link_list: MessageLinkList,
	file_list: Vec<AttachFile>,
	mention_id_list: Vec<i64>,
	file_box: gtk::Box,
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
	uid: Option<String>,
	icon: Option<gdk_pixbuf::Pixbuf>,
	fetching: bool,
}

struct App {
	config: Config,
	db: std::sync::Arc<db::Db>,
	settings: Settings,
	font_family: String,
	font_css: gtk::CssProvider,
	theme_name: String,
	theme_css: gtk::CssProvider,
	group_icon_shape: String,
	group_icon_css: gtk::CssProvider,
	background_css: gtk::CssProvider,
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
	entry: gtk::TextView,
	//メイン入力欄でIMEプリエディット中か。変換中のEnter確定や
	//候補選択の上下キーを送信・編集操作と取り違えないため
	entry_preedit_active: Rc<Cell<bool>>,
	send_button: gtk::Button,
	//送信待ちの添付ファイルと、その表示バー
	pending_file_list: Vec<std::path::PathBuf>,
	pending_file_bar: gtk::ScrolledWindow,
	pending_file_box: gtk::Grid,
	//添付画像のキャッシュ(ファイルID→Pixbuf。失敗はNoneで覚えて再取得しない)
	file_image_cache: HashMap<i64, Option<gdk_pixbuf::Pixbuf>>,
	//表示用テクスチャのキャッシュ(遷移ごとの再アップロードを防ぐ)
	file_texture_cache: HashMap<i64, gdk::Texture>,
	//GIF等のアニメーション(静止画は入れない)
	file_animation_cache: HashMap<i64, std::path::PathBuf>,
	file_image_fetching: HashSet<i64>,
	//添付ファイル先頭バイトのキャッシュ(バイナリ16進数プレビュー用)
	file_head_cache: HashMap<i64, Option<Vec<u8>>>,
	file_head_fetching: HashSet<i64>,
	emoji_image_fetching: HashSet<i64>,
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
	//グループID→未読部屋IDの集合。グループアイコン右下の緑丸用
	group_unread_room_map: HashMap<i64, HashSet<i64>>,
	//部屋ID→グループID。ストリーミング新着をグループ未読へ反映するため
	room_group_map: HashMap<i64, i64>,
	//既読更新POSTの間引き(部屋ID, 最後に送った時刻)
	ack_last_sent: Option<(i64, std::time::Instant)>,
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
	//スクロール位置保持用。見えていた行(アンカー)と、その行の上端から
	//表示上端までのずれ、世代。過去履歴の挿入と、表示中より上の行で
	//添付画像等の読み込み完了により高さが変わる場合の両方で使う。
	//世代は、古い復元ループが新しいアンカーを消さないための目印
	pending_scroll_anchor: Rc<RefCell<Option<(gtk::ListBoxRow, f64, u64)>>>,
	scroll_anchor_generation: u64,
	//部屋を開いた直後、遡っていた位置へ戻る途中か(部屋ID, メッセージID, ずれ)
	restore_scroll: Option<(i64, i64, f64)>,
	//キャッシュから表示中はキャッシュへ書き戻さない
	inserting_from_cache: bool,
	//スクロール位置の保存を間引くための前回保存時刻
	scroll_save_last: std::time::Instant,
	//一番下に張り付いているか。新規メッセージで自動スクロールする条件で、
	//画像読み込み等でアイテムの高さが変わっても下端を保つために使う
	stick_to_bottom: Rc<Cell<bool>>,
	//過去履歴の挿入中は下端追従を止める
	inserting_older: bool,
	//モーダルダイアログ表示中はジョブ・イベント処理を止めるための深さ。
	//run_dialogは入れ子のメインループを回すので、表示中にポーリングが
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

//---------- GTK4移行ヘルパー ----------
//Box::pack_startの代替。expandは向きに応じてhexpand/vexpandへ、
//paddingは向きに応じた両側マージンへ読み替える
fn pack_start(
	parent: &gtk::Box,
	child: &impl IsA<gtk::Widget>,
	expand: bool,
	_fill: bool,
	padding: u32,
) {
	if expand {
		if parent.orientation() == gtk::Orientation::Horizontal {
			child.set_hexpand(true);
		} else {
			child.set_vexpand(true);
		}
	}
	if padding > 0 {
		if parent.orientation() == gtk::Orientation::Horizontal {
			child.set_margin_start(padding as i32);
			child.set_margin_end(padding as i32);
		} else {
			child.set_margin_top(padding as i32);
			child.set_margin_bottom(padding as i32);
		}
	}
	parent.append(child);
}

//横スクロール領域で縦ホイールを横スクロールへ変換する。
//Linuxでは縦ホイールが横スクロールへ回らないため。
//中身が収まっているときと端まで来たときは親へ渡す
fn add_vertical_wheel_to_horizontal_scroll(scroll: &gtk::ScrolledWindow) {
	let scroll_controller = gtk::EventControllerScroll::new(
		gtk::EventControllerScrollFlags::VERTICAL,
	);
	let adjustment = scroll.hadjustment();
	scroll_controller.connect_scroll(move |_, _, dy| {
		let lower = adjustment.lower();
		let upper = (adjustment.upper() - adjustment.page_size()).max(lower);
		if upper <= lower {
			return glib::Propagation::Proceed;
		}
		let value = (adjustment.value() + dy * 60.0).clamp(lower, upper);
		if value == adjustment.value() {
			return glib::Propagation::Proceed;
		}
		adjustment.set_value(value);
		glib::Propagation::Stop
	});
	scroll.add_controller(scroll_controller);
}

//Container::childrenの代替
fn children_of(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
	let mut list = Vec::new();
	let mut child = widget.first_child();
	while let Some(current) = child {
		child = current.next_sibling();
		list.push(current);
	}
	list
}

//Dialog::runの代替。responseシグナルで入れ子メインループを止めて同期化する。
//モーダル表示中のポーリング停止は呼び出し側のmodal_depthが担う
fn run_dialog(dialog: &impl IsA<gtk::Dialog>) -> gtk::ResponseType {
	let dialog = dialog.upcast_ref::<gtk::Dialog>();
	let main_loop = glib::MainLoop::new(None, false);
	let response_cell = Rc::new(Cell::new(gtk::ResponseType::None.into_glib()));
	let response_clone = response_cell.clone();
	let loop_clone = main_loop.clone();
	dialog.connect_response(move |_, response| {
		response_clone.set(response.into_glib());
		loop_clone.quit();
	});
	dialog.present();
	main_loop.run();
	//responseシグナルで受けた値そのものなので安全
	unsafe { gtk::ResponseType::from_glib(response_cell.get()) }
}

//Menu/MenuItemの代替。Popoverにボタンを縦に並べる素のGTK4メニュー。
//項目は(ラベル, 有効か, 押したときの処理)
type PopoverMenuItemList = Vec<(&'static str, bool, Box<dyn Fn()>)>;
fn show_popover_menu(
	parent: &impl IsA<gtk::Widget>,
	pointing: Option<gdk::Rectangle>,
	item_list: PopoverMenuItemList,
) {
	let popover = gtk::Popover::new();
	let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
	for (label, sensitive, action) in item_list {
		let button = gtk::Button::with_label(label);
		button.set_has_frame(false);
		if let Some(child) = button.child() {
			child.set_halign(gtk::Align::Start);
		}
		button.set_sensitive(sensitive);
		let popover_clone = popover.clone();
		button.connect_clicked(move |_| {
			popover_clone.popdown();
			action();
		});
		vbox.append(&button);
	}
	popover.set_child(Some(&vbox));
	popover.set_parent(parent);
	if let Some(rectangle) = pointing {
		popover.set_pointing_to(Some(&rectangle));
	}
	popover.popup();
}

//cairoサーフェス(ARGB32・事前乗算)をPixbuf(RGBA)へ変換する。
//GTK3のgdk::pixbuf_get_from_surfaceの代替
fn surface_to_pixbuf(surface: &mut cairo::ImageSurface, size: i32) -> gdk_pixbuf::Pixbuf {
	surface.flush();
	let stride = surface.stride();
	let mut data = vec![0u8; (size * size * 4) as usize];
	{
		//data()はサーフェスの参照が他に残っていると失敗するため、
		//cloneせず所有者から直接読む
		let source = surface.data().expect("surface data");
		for y in 0..size {
			for x in 0..size {
				let src = (y * stride + x * 4) as usize;
				let dst = ((y * size + x) * 4) as usize;
				if src + 3 >= source.len() {
					continue;
				}
				//ARGB32はリトルエンディアンでB,G,R,A順・事前乗算済み
				let (b, g, r, a) = (
					source[src] as u32,
					source[src + 1] as u32,
					source[src + 2] as u32,
					source[src + 3] as u32,
				);
				let unpremultiply = |value: u32| -> u8 {
					((value * 255 + a / 2).checked_div(a).unwrap_or(0)).min(255) as u8
				};
				data[dst] = unpremultiply(r);
				data[dst + 1] = unpremultiply(g);
				data[dst + 2] = unpremultiply(b);
				data[dst + 3] = a as u8;
			}
		}
	}
	gdk_pixbuf::Pixbuf::from_mut_slice(
		data,
		gdk_pixbuf::Colorspace::Rgb,
		true,
		8,
		size,
		size,
		size * 4,
	)
}

//Image::from_pixbuf / set_from_pixbufの代替(Texture経由)
fn make_icon_image(pixbuf: &gdk_pixbuf::Pixbuf) -> gtk::Image {
	let image = gtk::Image::new();
	set_icon_image(&image, pixbuf);
	image
}

fn set_icon_image(image: &gtk::Image, pixbuf: &gdk_pixbuf::Pixbuf) {
	image.set_paintable(Some(&gdk::Texture::for_pixbuf(pixbuf)));
	image.set_pixel_size(pixbuf.width());
}

//gtk::events_pending / main_iterationの代替
fn pump_main_context() {
	while glib::MainContext::default().pending() {
		glib::MainContext::default().iteration(false);
	}
}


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
		format!("エラーが発生しました。\n▼詳細\n{}", detail),
	);
	app.modal_depth.set(app.modal_depth.get() + 1);
	run_dialog(&dialog);
	app.modal_depth.set(app.modal_depth.get() - 1);
	dialog.destroy();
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
	content.append(&label);
	content.append(&entry);
	app.modal_depth.set(app.modal_depth.get() + 1);
	let response = run_dialog(&dialog);
	app.modal_depth.set(app.modal_depth.get() - 1);
	let text = entry.text().to_string();
	dialog.destroy();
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

//本文中のリンク範囲(開始offset, 終了offset, URL)
type MessageLinkList = Rc<RefCell<Vec<(i32, i32, String)>>>;

//本文中の絵文字表示サイズ
const EMOJI_DISPLAY_SIZE: i32 = 28;

//絵文字画像のキャッシュ(絵文字ID→28px Pixbuf。失敗はNoneで覚える)。
//GUIスレッド専用なのでthread_localに置く
thread_local! {
	static EMOJI_IMAGE_CACHE: RefCell<HashMap<i64, Option<gdk_pixbuf::Pixbuf>>> =
		RefCell::new(HashMap::new());
}

fn emoji_image_cached(id: i64) -> Option<Option<gdk_pixbuf::Pixbuf>> {
	EMOJI_IMAGE_CACHE.with(|cache| cache.borrow().get(&id).cloned())
}

thread_local! {
	static EMOJI_TEXTURE_CACHE: RefCell<HashMap<i64, Option<gdk::Texture>>> =
		RefCell::new(HashMap::new());
}

//絵文字テクスチャを取る。サムネイルPNGがあればその場で読んで
//デコードする(56px PNGなので速い)。無ければNoneで、
//呼び出し側がensure_emoji_imageで非同期取得する
fn emoji_texture(id: i64) -> Option<gdk::Texture> {
	if let Some(texture) =
		EMOJI_TEXTURE_CACHE.with(|cache| cache.borrow().get(&id).cloned())
	{
		return texture;
	}
	//ファイル読みとデコードはGUIスレッドでやらない(スクロールが重くなる)。
	//無ければNoneで、呼び出し側がensure_emoji_imageで裏取得する
	let pixbuf = emoji_image_cached(id)?;
	let texture = pixbuf.map(|pixbuf| gdk::Texture::for_pixbuf(&pixbuf));
	EMOJI_TEXTURE_CACHE.with(|cache| {
		cache.borrow_mut().insert(id, texture.clone());
	});
	texture
}

//ロード中の絵文字の代わりに出す半透明の灰色四角
fn emoji_placeholder_texture() -> gdk::Texture {
	thread_local! {
		static PLACEHOLDER: RefCell<Option<gdk::Texture>> =
			RefCell::new(None);
	}
	PLACEHOLDER.with(|stored| {
		let mut borrowed = stored.borrow_mut();
		if let Some(texture) = borrowed.as_ref() {
			return texture.clone();
		}
		let pixbuf = gdk_pixbuf::Pixbuf::new(
			gdk_pixbuf::Colorspace::Rgb,
			true,
			8,
			EMOJI_DISPLAY_SIZE,
			EMOJI_DISPLAY_SIZE,
		)
		.expect("placeholder pixbuf");
		//テクスチャは乗算済みアルファ前提なので、RGBもアルファ分だけ暗くする。
		//そうしないと環境によって透明になって空白に見える
		pixbuf.fill(0x555555aa);
		let texture = gdk::Texture::for_pixbuf(&pixbuf);
		*borrowed = Some(texture.clone());
		texture
	})
}

//GIF/APNG絵文字のアニメーション(フレームテクスチャ列)
struct EmojiAnimation {
	frame_list: Vec<(gdk::Texture, u32)>,
	total_ms: u64,
	width: i32,
	height: i32,
}

thread_local! {
	static EMOJI_ANIMATION_CACHE: RefCell<
		HashMap<i64, Option<Rc<EmojiAnimation>>>,
	> = RefCell::new(HashMap::new());
	static EMOJI_ANIMATION_EPOCH: std::time::Instant =
		std::time::Instant::now();
}

fn emoji_animation(id: i64) -> Option<Rc<EmojiAnimation>> {
	EMOJI_ANIMATION_CACHE
		.with(|cache| cache.borrow().get(&id).cloned())
		.flatten()
}

thread_local! {
	static EMOJI_ANIMATION_FETCHING: RefCell<HashSet<i64>> =
		RefCell::new(HashSet::new());
}

//GIF/APNGのフレーム取得を裏でやる。GUIスレッドで全フレームを
//デコードすると固まるため。終わったらJobで戻る
fn emoji_animation_request(app: &SharedApp, id: i64) {
	let known = EMOJI_ANIMATION_CACHE
		.with(|cache| cache.borrow().contains_key(&id));
	if known
		|| EMOJI_ANIMATION_FETCHING.with(|set| set.borrow().contains(&id))
	{
		return;
	}
	EMOJI_ANIMATION_FETCHING.with(|set| {
		set.borrow_mut().insert(id);
	});
	let sender = app.borrow().job_sender.clone();
	std::thread::spawn(move || {
		let frames = emoji::image_cache_read(id)
			.and_then(|data| emoji::decode_animation(&data));
		let _ = sender.send(Job::EmojiAnimation(id, frames));
	});
}

fn build_emoji_animation(
	frame_list: Vec<emoji::AnimFrame>,
) -> Rc<EmojiAnimation> {
	let mut total_ms = 0u64;
	let mut width = EMOJI_DISPLAY_SIZE;
	let mut height = EMOJI_DISPLAY_SIZE;
	let texture_list: Vec<(gdk::Texture, u32)> = frame_list
		.into_iter()
		.map(|frame| {
			total_ms += frame.delay_ms as u64;
			let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
				&glib::Bytes::from(&frame.rgba),
				gdk_pixbuf::Colorspace::Rgb,
				true,
				8,
				frame.width as i32,
				frame.height as i32,
				frame.width as i32 * 4,
			);
			//表示28pxの2倍まで縮小する
			let ratio = f64::min(
				56.0 / frame.height as f64,
				448.0 / frame.width as f64,
			);
			let scaled_width = ((frame.width as f64 * ratio) as i32).max(1);
			let scaled_height =
				((frame.height as f64 * ratio) as i32).max(1);
			width = (scaled_width / 2).max(1);
			height = (scaled_height / 2).max(1);
			let scaled = pixbuf
				.scale_simple(
					scaled_width,
					scaled_height,
					gdk_pixbuf::InterpType::Bilinear,
				)
				.unwrap_or(pixbuf);
			(gdk::Texture::for_pixbuf(&scaled), frame.delay_ms)
		})
		.collect();
	Rc::new(EmojiAnimation {
		frame_list: texture_list,
		total_ms: total_ms.max(1),
		width,
		height,
	})
}

impl EmojiAnimation {
	fn frame_index(&self) -> usize {
		let elapsed = EMOJI_ANIMATION_EPOCH
			.with(|epoch| epoch.elapsed().as_millis() as u64)
			% self.total_ms;
		let mut acc = 0u64;
		for (index, (_, delay)) in self.frame_list.iter().enumerate() {
			acc += *delay as u64;
			if elapsed < acc {
				return index;
			}
		}
		self.frame_list.len() - 1
	}
	fn texture(&self) -> &gdk::Texture {
		&self.frame_list[self.frame_index()].0
	}
}

//本文へ入れるアニメーション絵文字のPaintable。
//タイマーでフレームが変わったらinvalidateする
mod emoji_paintable_imp {
	use super::*;
	use gtk::subclass::prelude::*;

	pub struct EmojiPaintable {
		pub(super) animation: RefCell<Option<Rc<EmojiAnimation>>>,
		pub(super) texture: RefCell<Option<gdk::Texture>>,
		pub(super) width: Cell<i32>,
		pub(super) height: Cell<i32>,
		pub(super) last_frame: Cell<usize>,
		pub(super) placeholder: Cell<bool>,
	}

	impl Default for EmojiPaintable {
		fn default() -> Self {
			Self {
				animation: RefCell::new(None),
				texture: RefCell::new(None),
				width: Cell::new(EMOJI_DISPLAY_SIZE),
				height: Cell::new(EMOJI_DISPLAY_SIZE),
				last_frame: Cell::new(usize::MAX),
				placeholder: Cell::new(false),
			}
		}
	}

	#[glib::object_subclass]
	impl ObjectSubclass for EmojiPaintable {
		const NAME: &'static str = "RumiEmojiPaintable";
		type Type = super::EmojiPaintable;
		type ParentType = glib::Object;
		type Interfaces = (gdk::Paintable,);
	}

	impl ObjectImpl for EmojiPaintable {}

	impl PaintableImpl for EmojiPaintable {
		fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
			if self.placeholder.get() {
				snapshot.append_color(
					&gdk::RGBA::new(0.5, 0.5, 0.5, 0.66),
					&gtk::graphene::Rect::new(
						0.0,
						0.0,
						width as f32,
						height as f32,
					),
				);
				return;
			}
			let texture = match self.animation.borrow().as_ref() {
				Some(animation) => Some(animation.texture().clone()),
				None => self.texture.borrow().clone(),
			};
			if let Some(texture) = texture {
				snapshot.append_texture(
					&texture,
					&gtk::graphene::Rect::new(
						0.0,
						0.0,
						width as f32,
						height as f32,
					),
				);
			}
		}
		fn intrinsic_width(&self) -> i32 {
			self.width.get()
		}
		fn intrinsic_height(&self) -> i32 {
			self.height.get()
		}
		fn intrinsic_aspect_ratio(&self) -> f64 {
			self.width.get() as f64 / self.height.get().max(1) as f64
		}
	}
}

glib::wrapper! {
	pub struct EmojiPaintable(ObjectSubclass<emoji_paintable_imp::EmojiPaintable>)
		@implements gdk::Paintable;
}

thread_local! {
	static EMOJI_PAINTABLE_LIST: RefCell<Vec<glib::WeakRef<EmojiPaintable>>> =
		RefCell::new(Vec::new());
	static EMOJI_PAINTABLE_TIMER: Cell<bool> = Cell::new(false);
}

fn make_emoji_paintable(animation: Rc<EmojiAnimation>) -> EmojiPaintable {
	use gtk::subclass::prelude::ObjectSubclassIsExt;
	let paintable: EmojiPaintable = glib::Object::new();
	paintable.imp().width.set(animation.width);
	paintable.imp().height.set(animation.height);
	*paintable.imp().animation.borrow_mut() = Some(animation);
	EMOJI_PAINTABLE_LIST.with(|list| {
		list.borrow_mut().push(paintable.downgrade());
	});
	if EMOJI_PAINTABLE_TIMER.with(|timer| timer.replace(true)) == false {
		glib::timeout_add_local(Duration::from_millis(50), move || {
			use gtk::subclass::prelude::ObjectSubclassIsExt;
			EMOJI_PAINTABLE_LIST.with(|list| {
				list.borrow_mut().retain(|weak| {
					let Some(paintable) = weak.upgrade() else {
						return false;
					};
					let imp = paintable.imp();
					if let Some(animation) = imp.animation.borrow().as_ref() {
						let frame = animation.frame_index();
						if imp.last_frame.replace(frame) != frame {
							paintable.invalidate_contents();
						}
					}
					true
				});
			});
			glib::ControlFlow::Continue
		});
	}
	paintable
}

//静止画絵文字・プレースホルダー用Paintable。
//Textureを直接入れると環境によって空白になるため、
//アニメーションと同じ自前Paintableで描く
fn make_static_emoji_paintable(
	texture: gdk::Texture,
	width: i32,
	height: i32,
) -> EmojiPaintable {
	use gtk::subclass::prelude::ObjectSubclassIsExt;
	let paintable: EmojiPaintable = glib::Object::new();
	paintable.imp().width.set(width);
	paintable.imp().height.set(height);
	*paintable.imp().texture.borrow_mut() = Some(texture);
	paintable
}

//メッセージ本文をTextViewへ描く。:ID:は絵文字画像に置き換え、
//まだ取得できていない分は:ID:のまま出して取得を開始する。
//戻り値は取得が必要な絵文字ID一覧
fn render_message_body(
	body: &gtk::TextView,
	link_list: &MessageLinkList,
	text: &str,
) -> Vec<i64> {
	//<@内部ID>は対応が分かる分だけ@UID表示に戻す
	let display_text = mention::display_text(text);
	let text = display_text.as_str();
	let buffer = body.buffer();
	buffer.set_text("");
	//リンク用タグ(無ければ作る)
	let tag_table = buffer.tag_table();
	let link_tag = match tag_table.lookup("message-link") {
		Some(tag) => tag,
		None => {
			let tag = gtk::TextTag::new(Some("message-link"));
			tag.set_foreground(Some("#1a5fb4"));
			tag.set_underline(pango::Underline::Single);
			tag_table.add(&tag);
			tag
		}
	};
	let mut missing_list = Vec::new();
	let mut links: Vec<(i32, i32, String)> = Vec::new();
	for segment in emoji::split_display_segments(text) {
		match segment {
			emoji::Segment::Text(segment_text) => {
				//URL部分だけリンクタグを付ける
				let mut pos = 0;
				while let Some((start, end)) = find_url(&segment_text, pos) {
					if start > pos {
						buffer.insert(&mut buffer.end_iter(), &segment_text[pos..start]);
					}
					let url = &segment_text[start..end];
					let display = url_display_text(url);
					let link_start = buffer.end_iter().offset();
					buffer.insert(&mut buffer.end_iter(), &display);
					let link_end = buffer.end_iter().offset();
					buffer.apply_tag(
						&link_tag,
						&buffer.iter_at_offset(link_start),
						&buffer.iter_at_offset(link_end),
					);
					links.push((link_start, link_end, url.to_string()));
					pos = end;
				}
				if pos < segment_text.len() {
					buffer.insert(&mut buffer.end_iter(), &segment_text[pos..]);
				}
			}
			emoji::Segment::Emoji(id) => {
				if let Some(animation) = emoji_animation(id) {
					buffer.insert_paintable(
						&mut buffer.end_iter(),
						&make_emoji_paintable(animation),
					);
					continue;
				}
				//GIF/APNGはフレーム取得が終わるまで静止画で出し、
				//取得開始のため不足一覧へ入れる
				let animated_pending = EMOJI_ANIMATION_CACHE
					.with(|cache| cache.borrow().contains_key(&id))
					== false
					&& emoji::registry_by_id(id).is_some_and(|info| {
						info.mimetype == "image/gif"
							|| info.mimetype == "image/apng"
					});
				if animated_pending {
					missing_list.push(id);
				}
				match emoji_image_cached(id) {
					Some(Some(pixbuf)) => {
						buffer.insert_paintable(
							&mut buffer.end_iter(),
							&make_static_emoji_paintable(
								gdk::Texture::for_pixbuf(&pixbuf),
								pixbuf.width(),
								pixbuf.height(),
							),
						);
					}
					cached => {
						//ロード中・取得失敗は灰色四角を出しておく。
						//Paintableだと環境によって空白になるため文字で出す
						if cached.is_none() {
							missing_list.push(id);
						}
						let start = buffer.end_iter().offset();
						buffer.insert(&mut buffer.end_iter(), &format!(":{}:", id));
						let tag_table = buffer.tag_table();
						let tag = match tag_table.lookup("emoji-placeholder")
						{
							Some(tag) => tag,
							None => {
								let tag = gtk::TextTag::new(Some(
									"emoji-placeholder",
								));
								tag.set_foreground(Some("#808080"));
								tag.set_scale(1.8);
								tag_table.add(&tag);
								tag
							}
						};
						buffer.apply_tag(
							&tag,
							&buffer.iter_at_offset(start),
							&buffer.end_iter(),
						);
					}
				}
			}
		}
	}
	*link_list.borrow_mut() = links;
	missing_list
}

//絵文字画像の取得を開始する(lookup→URLから画像)。
//取得できたらJob::EmojiImageで戻り、該当行が再描画される
fn ensure_emoji_image(app: &SharedApp, emoji_id: i64) {
	thread_local! {
		static QUEUE: RefCell<Option<Sender<i64>>> = RefCell::new(None);
	}
	{
		let mut borrowed = app.borrow_mut();
		if emoji_image_cached(emoji_id).is_some()
			|| borrowed.emoji_image_fetching.contains(&emoji_id)
		{
			return;
		}
		borrowed.emoji_image_fetching.insert(emoji_id);
	}
	//取得は4本のワーカーで回す。絵文字ごとにスレッドを
	//起こすとスクロール時に大量発生して重くなるため
	let queue = QUEUE.with(|queue| {
		let mut borrowed = queue.borrow_mut();
		if borrowed.is_none() {
			let (sender, receiver) = channel::<i64>();
			let receiver = std::sync::Arc::new(std::sync::Mutex::new(receiver));
			let job_sender = app.borrow().job_sender.clone();
			for _ in 0..4 {
				let receiver = receiver.clone();
				let job_sender = job_sender.clone();
				std::thread::spawn(move || loop {
					let emoji_id = {
						let locked = receiver.lock().unwrap();
						locked.recv()
					};
					let Ok(emoji_id) = emoji_id else {
						break;
					};
					//サムネイルPNG優先。無ければ原本(キャッシュ/取得)から作る
					let data =
						emoji::ensure_thumbnail(emoji_id, None).or_else(|| {
							let info = emoji::registry_by_id(emoji_id)
								.or_else(|| emoji::lookup_by_id(emoji_id))?;
							let data = net::http_get_url(&info.url)?;
							emoji::image_cache_write(emoji_id, &data);
							emoji::ensure_thumbnail(emoji_id, Some(&data))
								.or(Some(data))
						});
					let _ = job_sender.send(Job::EmojiImage(emoji_id, data));
				});
			}
			*borrowed = Some(sender);
		}
		borrowed.clone().expect("queue")
	});
	let _ = queue.send(emoji_id);
}

//行の本文を再描画し、不足している絵文字の取得を開始する
fn refresh_message_body(app: &SharedApp, row_index: usize) {
	let (body, link_list, text) = {
		let borrowed = app.borrow();
		match borrowed.rows.get(row_index) {
			Some(row) => (
				row.body.clone(),
				row.body_link_list.clone(),
				row.text.clone(),
			),
			None => return,
		}
	};
	let missing_list = render_message_body(&body, &link_list, &text);
	for id in missing_list {
		ensure_emoji_image(app, id);
		emoji_animation_request(app, id);
	}
}

//---------- アイコン ----------
fn make_circular_pixbuf(source: &gdk_pixbuf::Pixbuf, size: i32) -> gdk_pixbuf::Pixbuf {
	let scaled = source
		.scale_simple(size, size, gdk_pixbuf::InterpType::Bilinear)
		.unwrap_or_else(|| source.clone());
	let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, size, size)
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
surface_to_pixbuf(&mut surface, size)
}

fn make_default_icon(user_id: i64, name: &str, size: i32) -> gdk_pixbuf::Pixbuf {
	let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, size, size)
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
surface_to_pixbuf(&mut surface, size)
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
			uid: None,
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
			let mut uid = None;
			let mut icon_url = None;
			if let Ok(root) = net::unsigned_api(
				&config.account_url,
				"GET",
				&format!("/api/user/{}", user_id),
				None,
			) {
				if let Some(id_dict) = root.get("ID") {
					name = value_text(id_dict.get("NAME"));
					uid = value_text(id_dict.get("UID"));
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
			let _ = sender.send(Job::Profile(user_id, name, uid, icon_data));
		});
	}

	fn refresh_profile_display(&mut self, user_id: i64) {
		let name = self.display_name(user_id);
		let pixbuf = self.icon_pixbuf(user_id, 36);
		for row in &self.rows {
			if row.user_id == user_id {
				set_icon_image(&row.icon, &pixbuf);
				self.update_row_head(row);
			}
		}
		if user_id == self.self_user_id {
			self.self_name.set_text(&name);
			let self_pixbuf = self.icon_pixbuf(user_id, 40);
			set_icon_image(&self.self_icon, &self_pixbuf);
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
			set_selectable_label_text(&row.head, &head);
		}
	}
}

//---------- メッセージ行 ----------
//文字選択を解除する
fn clear_label_selection(label: &gtk::Label) {
	label.select_region(0, 0);
}

//選択可能ラベルのテキスト更新。古い選択位置が残ったまま短いテキストへ
//差し替えると、macOSのGTK4/Pangoで
//pango_layout_get_cursor_posのassertionが出ることがあるため、先に解除する
fn set_selectable_label_text(label: &gtk::Label, text: &str) {
	if label.selection_bounds().is_some() {
		clear_label_selection(label);
	}
	label.set_text(text);
}

fn set_selectable_label_markup(label: &gtk::Label, markup: &str) {
	if label.selection_bounds().is_some() {
		clear_label_selection(label);
	}
	label.set_markup(markup);
}

//メイン入力欄(TextView)の現在テキスト
fn entry_text(entry: &gtk::TextView) -> String {
	let buffer = entry.buffer();
	buffer
		.text(&buffer.start_iter(), &buffer.end_iter(), false)
		.to_string()
}

//メイン入力欄のプログラム的テキスト置換。IMのプリエディット状態が
//残ったまま置き換えないよう、先にリセットする。カーソルは末尾へ置く
fn set_entry_text(entry: &gtk::TextView, text: &str) {
	entry.reset_im_context();
	let buffer = entry.buffer();
	buffer.set_text(text);
	buffer.place_cursor(&buffer.end_iter());
}

//選択可能にして、フォーカスが外れたら選択を解除する。
//他の場所をクリックしたときに選択が残らないようにするため
fn make_label_selectable(label: &gtk::Label, app: &SharedApp) {
	label.set_selectable(true);
	let focus_controller = gtk::EventControllerFocus::new();
	let label_clone = label.clone();
	focus_controller.connect_leave(move |_| {
		clear_label_selection(&label_clone);
	});
	label.add_controller(focus_controller);
	//クリックしたことを記録する。window側の選択解除がこのイベントだけ素通しし、
	//ダブルクリックの単語選択・トリプルクリックの行選択を消さないようにするため。
	//座標はサーフェス座標で、window側も同じ値を見る
	let selection_label_press = app.borrow().selection_label_press.clone();
	let press_controller = gtk::EventControllerLegacy::new();
	press_controller.connect_event(move |_, event| {
		if event.event_type() == gdk::EventType::ButtonPress {
			let (x, y) = event.position().unwrap_or((0.0, 0.0));
			selection_label_press.set((event.time(), x as i32, y as i32));
		}
		glib::Propagation::Proceed
	});
	label.add_controller(press_controller);
}

//添付画像の表示サイズ上限
const ATTACH_IMAGE_MAX_WIDTH: i32 = 480;
const ATTACH_IMAGE_MAX_HEIGHT: i32 = 360;

fn scale_attach_pixbuf(pixbuf: &gdk_pixbuf::Pixbuf) -> gdk_pixbuf::Pixbuf {
	let width = pixbuf.width();
	let height = pixbuf.height();
	if width <= ATTACH_IMAGE_MAX_WIDTH && height <= ATTACH_IMAGE_MAX_HEIGHT {
		return pixbuf.clone();
	}
	let ratio = f64::min(
		ATTACH_IMAGE_MAX_WIDTH as f64 / width as f64,
		ATTACH_IMAGE_MAX_HEIGHT as f64 / height as f64,
	);
	let new_width = ((width as f64 * ratio) as i32).max(1);
	let new_height = ((height as f64 * ratio) as i32).max(1);
	pixbuf
		.scale_simple(new_width, new_height, gdk_pixbuf::InterpType::Bilinear)
		.unwrap_or_else(|| pixbuf.clone())
}

//mimetypeから拡張子を引く(保存・既定アプリ用)
fn extension_from_mimetype(mimetype: &str) -> &'static str {
	match mimetype {
		"image/png" => "png",
		"image/jpeg" => "jpg",
		"image/gif" => "gif",
		"image/webp" => "webp",
		"image/avif" => "avif",
		"image/jxl" => "jxl",
		"image/bmp" => "bmp",
		"image/svg+xml" => "svg",
		"video/mp4" => "mp4",
		"video/webm" => "webm",
		"application/pdf" => "pdf",
		"application/zip" => "zip",
		"text/plain" => "txt",
		_ => "bin",
	}
}

//添付ファイルの原本をダウンロードして指定パスへ書く(別スレッド)。
//完了したらon_done(成功したか)をメインスレッドで呼ぶ
fn download_file_to(url: String, path: std::path::PathBuf, on_done: impl Fn(bool) + 'static) {
	download_file_to_progress(url, path, |_, _| {}, on_done);
}

//キャッシュへ落として、完了したらキャッシュ情報をSQLへ記録する
fn download_to_cache(
	app: &SharedApp,
	file: &AttachFile,
	on_progress: impl Fn(u64, Option<u64>) + 'static,
	on_done: impl Fn(bool) + 'static,
) {
	let db = app.borrow().db.clone();
	let file_id = file.id;
	let mimetype = file.mimetype.clone();
	let path = viewer_temp_path(file);
	let path_record = path.clone();
	download_file_to_progress(file.url.clone(), path, on_progress, move |ok| {
		if ok {
			db.cache_file_record(file_id, &mimetype, &path_record);
		}
		on_done(ok);
	});
}

//原本をファイルへストリーミングダウンロードする(サイズ上限なし、別スレッド)
fn download_file_to_progress(
	url: String,
	path: std::path::PathBuf,
	on_progress: impl Fn(u64, Option<u64>) + 'static,
	on_done: impl Fn(bool) + 'static,
) {
	let (sender, receiver) = channel::<DownloadEvent>();
	std::thread::spawn(move || {
		let progress_sender = sender.clone();
		//途中まで落ちたファイルを完成品と誤認しないよう.partへ落としてから移す
		let part_path = unique_temp_path(&path);
		let downloaded =
			net::http_download_url_to_file(&url, &part_path, &move |received, total| {
				let _ = progress_sender.send(DownloadEvent::Progress(received, total));
			});
		let ok = if downloaded {
			std::fs::rename(&part_path, &path).is_ok()
		} else {
			let _ = std::fs::remove_file(&part_path);
			false
		};
		let _ = sender.send(DownloadEvent::Done(ok));
	});
	glib::timeout_add_local(Duration::from_millis(100), move || loop {
		match receiver.try_recv() {
			Ok(DownloadEvent::Progress(received, total)) => {
				on_progress(received, total);
			}
			Ok(DownloadEvent::Done(ok)) => {
				on_done(ok);
				return glib::ControlFlow::Break;
			}
			Err(std::sync::mpsc::TryRecvError::Empty) => {
				return glib::ControlFlow::Continue;
			}
			Err(std::sync::mpsc::TryRecvError::Disconnected) => {
				on_done(false);
				return glib::ControlFlow::Break;
			}
		}
	});
}

enum DownloadEvent {
	Progress(u64, Option<u64>),
	Done(bool),
}

//バイナリ/テキストビュワーで表示する上限。
//全体をメモリへ読まず、キャッシュファイルから少しずつ読んで表示する。
//テキストは従来の上限まで、16進ダンプは表示文字列が約4.6倍に膨らむため少なめにする
const BINARY_VIEWER_TEXT_LIMIT: u64 = 16 * 1024 * 1024;
const BINARY_VIEWER_HEX_LIMIT: u64 = 1024 * 1024;

//バイナリの16進ダンプ(オフセット・大文字16進数・ASCII)
fn hex_dump_text(data: &[u8], offset: u64) -> String {
	let mut out = String::new();
	for (index, chunk) in data.chunks(16).enumerate() {
		out.push_str(&format!("{:08X}  ", offset + (index * 16) as u64));
		for i in 0..16 {
			if i == 8 {
				out.push(' ');
			}
			match chunk.get(i) {
				Some(byte) => out.push_str(&format!("{:02X} ", byte)),
				None => out.push_str("   "),
			}
		}
		out.push_str(" |");
		for byte in chunk {
			out.push(if (0x20..0x7F).contains(byte) {
				*byte as char
			} else {
				'.'
			});
		}
		out.push_str("|\n");
	}
	out
}

//ファイルの先頭limitバイトがテキストとして読めるか、
//少しずつ読んで確かめる(全体をメモリへ読まない)
fn is_text_file_head(path: &std::path::Path, limit: u64) -> bool {
	use std::io::Read;
	let mut file = match std::fs::File::open(path) {
		Ok(file) => file,
		Err(_) => return false,
	};
	let mut rest = limit;
	//チャンク境界で割れたマルチバイト文字の残り
	let mut pending: Vec<u8> = Vec::new();
	let mut buf = vec![0u8; 64 * 1024];
	while rest > 0 {
		let want = std::cmp::min(buf.len() as u64, rest) as usize;
		let read = match file.read(&mut buf[..want]) {
			Ok(0) => break,
			Ok(read) => read,
			Err(_) => return false,
		};
		rest -= read as u64;
		pending.extend_from_slice(&buf[..read]);
		let valid_len = match std::str::from_utf8(&pending) {
			Ok(_) => pending.len(),
			Err(error) => {
				if error.error_len().is_some() {
					return false;
				}
				error.valid_up_to()
			}
		};
		let text = match std::str::from_utf8(&pending[..valid_len]) {
			Ok(text) => text,
			Err(_) => return false,
		};
		if text.chars().any(|ch| {
			ch.is_control() && ch != '\n' && ch != '\r' && ch != '\t'
		}) {
			return false;
		}
		pending.drain(..valid_len);
	}
	//上限で切れた場合の未完成文字はテキスト扱いでよい。
	//ファイル末尾まで読んで残っている場合は壊れたUTF-8
	rest == 0 || pending.is_empty()
}

//キャッシュ済みファイルを少しずつ読んで、表示文字列を小分けに送る。
//テキストとして読めればテキスト、そうでなければ16進ダンプ
fn stream_binary_viewer(
	path: &std::path::Path,
	text_limit: u64,
	hex_limit: u64,
	sender: Sender<String>,
) {
	use std::io::Read;
	let len = match std::fs::metadata(path) {
		Ok(metadata) => metadata.len(),
		Err(_) => {
			let _ = sender.send("読み込みに失敗しました".to_string());
			return;
		}
	};
	if len == 0 {
		let _ = sender.send(String::new());
		return;
	}
	let is_text = is_text_file_head(path, text_limit);
	let limit = if is_text { text_limit } else { hex_limit };
	let mut file = match std::fs::File::open(path) {
		Ok(file) => file,
		Err(_) => {
			let _ = sender.send("読み込みに失敗しました".to_string());
			return;
		}
	};
	let mut rest = std::cmp::min(len, limit);
	let mut offset: u64 = 0;
	let mut pending: Vec<u8> = Vec::new();
	let chunk_size = if is_text { 64 * 1024 } else { 16 * 1024 };
	let mut buf = vec![0u8; chunk_size];
	while rest > 0 {
		let want = std::cmp::min(buf.len() as u64, rest) as usize;
		let read = match file.read(&mut buf[..want]) {
			Ok(0) => break,
			Ok(read) => read,
			Err(_) => break,
		};
		rest -= read as u64;
		if is_text {
			pending.extend_from_slice(&buf[..read]);
			let valid_len = match std::str::from_utf8(&pending) {
				Ok(_) => pending.len(),
				Err(error) => error.valid_up_to(),
			};
			if valid_len > 0 {
				let piece =
					String::from_utf8_lossy(&pending[..valid_len]).into_owned();
				pending.drain(..valid_len);
				if sender.send(piece).is_err() {
					return;
				}
			}
		} else {
			let piece = hex_dump_text(&buf[..read], offset);
			offset += read as u64;
			if sender.send(piece).is_err() {
				return;
			}
		}
	}
	if len > limit {
		let _ = sender.send(format!(
			"\n…(大きいため先頭{}だけ表示しています。全体は{}で、「保存」か「既定のアプリで開く」で開けます)\n",
			format_size(limit),
			format_size(len)
		));
	}
}

//キャッシュ済みファイルの内容を、別スレッドで少しずつ読んで
//バッファへ小分けに追加していく(GUIを固めない)
fn fill_binary_viewer(buffer: gtk::TextBuffer, path: std::path::PathBuf) {
	let (sender, receiver) = channel::<String>();
	std::thread::spawn(move || {
		stream_binary_viewer(
			&path,
			BINARY_VIEWER_TEXT_LIMIT,
			BINARY_VIEWER_HEX_LIMIT,
			sender,
		);
	});
	let mut started = false;
	glib::timeout_add_local(Duration::from_millis(16), move || {
		//1回に足すのは数片までにして、描画へ譲る
		for _ in 0..4 {
			match receiver.try_recv() {
				Ok(piece) => {
					if started == false {
						buffer.set_text(&piece);
						started = true;
					} else {
						let mut end = buffer.end_iter();
						buffer.insert(&mut end, &piece);
					}
				}
				Err(std::sync::mpsc::TryRecvError::Empty) => {
					return glib::ControlFlow::Continue;
				}
				Err(std::sync::mpsc::TryRecvError::Disconnected) => {
					if started == false {
						buffer.set_text("読み込みに失敗しました");
					}
					return glib::ControlFlow::Break;
				}
			}
		}
		glib::ControlFlow::Continue
	});
}

//バイナリ/テキストビュワー。原本はキャッシュへストリーミングで落としてから、
//少しずつ読んで表示する(16MiBを超えても開ける)
fn open_binary_viewer(app: &SharedApp, file: &AttachFile) {
	let text_view = gtk::TextView::new();
	text_view.set_editable(false);
	text_view.set_cursor_visible(false);
	text_view.set_monospace(true);
	text_view.buffer().set_text("読み込み中…");
	let scroll = gtk::ScrolledWindow::new();
	scroll.set_hexpand(true);
	scroll.set_vexpand(true);
	scroll.set_child(Some(&text_view));
	open_file_viewer(app, file, &scroll.upcast::<gtk::Widget>());

	let buffer = text_view.buffer();
	let path = viewer_temp_path(file);
	//ダウンロード済みなら再ダウンロードせず表示する
	if cached_viewer_path(&app.borrow().db.clone(), file).is_some() {
		fill_binary_viewer(buffer, path);
		return;
	}
	if let Some(dir) = path.parent() {
		if std::fs::create_dir_all(dir).is_err() {
			buffer.set_text("読み込みに失敗しました");
			return;
		}
	}
	let buffer_progress = buffer.clone();
	let path_done = path.clone();
	download_to_cache(
		app,
		file,
		move |received, total| {
			buffer_progress.set_text(&match total {
				Some(total) if total > 0 => format!(
					"読み込み中… {}% ({} / {})",
					received * 100 / total,
					format_size(received),
					format_size(total)
				),
				_ => format!("読み込み中… {}", format_size(received)),
			});
		},
		move |ok| {
			if ok {
				fill_binary_viewer(buffer.clone(), path_done.clone());
			} else {
				buffer.set_text("読み込みに失敗しました");
			}
		},
	);
}

//動画ビュワー。一時ファイルへダウンロードしてGtkVideoで再生する
fn open_video_viewer(app: &SharedApp, file: &AttachFile) {
	let label = gtk::Label::new(Some("読み込み中…"));
	label.set_hexpand(true);
	label.set_vexpand(true);
	let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
	pack_start(&container, &label, true, true, 0);
	open_file_viewer(app, file, &container.clone().upcast::<gtk::Widget>());

	let dir = net::cache_dir().join("viewer");
	if std::fs::create_dir_all(&dir).is_err() {
		label.set_text("読み込みに失敗しました");
		return;
	}
	let path = viewer_temp_path(file);
	//ダウンロード済みなら再ダウンロードせず再生する
	if cached_viewer_path(&app.borrow().db.clone(), file).is_some() {
		let video = gtk::Video::for_filename(Some(&path));
		video.set_autoplay(true);
		video.set_hexpand(true);
		video.set_vexpand(true);
		container.remove(&label);
		pack_start(&container, &video, true, true, 0);
		return;
	}
	let label_progress = label.clone();
	download_to_cache(
		app,
		file,
		move |received, total| {
			label_progress.set_text(&match total {
				Some(total) if total > 0 => format!(
					"読み込み中… {}% ({} / {})",
					received * 100 / total,
					format_size(received),
					format_size(total)
				),
				_ => format!("読み込み中… {}", format_size(received)),
			});
		},
		move |ok| {
		if ok == false {
			label.set_text("読み込みに失敗しました");
			return;
		}
		let video = gtk::Video::for_filename(Some(&path));
		video.set_autoplay(true);
		video.set_hexpand(true);
		video.set_vexpand(true);
		container.remove(&label);
		pack_start(&container, &video, true, true, 0);
		},
	);
}

//添付ファイルビュワーの共通枠。モーダルダイアログとして開き、
//上に「保存」「既定のアプリで開く」ボタンを付ける
//ビュワー用の一時ファイルパス
fn viewer_temp_path(file: &AttachFile) -> std::path::PathBuf {
	net::cache_dir()
		.join("viewer")
		.join(format!(
			"file-{}.{}",
			file.id,
			extension_from_mimetype(&file.mimetype)
		))
}

//既にダウンロード済みのキャッシュがあればそのパス(存在検知はSQL経由。
//DB導入前のキャッシュは見つけたら記録して引き継ぐ)
fn cached_viewer_path(
	db: &db::Db,
	file: &AttachFile,
) -> Option<std::path::PathBuf> {
	if let Some(path) = db.cache_file_path(file.id) {
		return Some(path);
	}
	let path = viewer_temp_path(file);
	match std::fs::metadata(&path) {
		Ok(metadata) if metadata.len() > 0 => {
			db.cache_file_record(file.id, &file.mimetype, &path);
			Some(path)
		}
		_ => None,
	}
}

//同時に走るスレッド同士でぶつからない一時パスを作る
//(同じ添付のサムネ取得とビュワー表示、複数動画のサムネ取得が並行するため)
fn unique_temp_path(path: &std::path::Path) -> std::path::PathBuf {
	static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
	let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
	let mut name = path
		.file_name()
		.map(|name| name.to_string_lossy().to_string())
		.unwrap_or_default();
	name.push_str(&format!(".{}-{}.part", std::process::id(), count));
	path.with_file_name(name)
}

//キャッシュへ書く(.part経由で半端なファイルを残さない)
fn write_cache_file(path: &std::path::Path, data: &[u8]) {
	if let Some(dir) = path.parent() {
		let _ = std::fs::create_dir_all(dir);
	}
	let part_path = unique_temp_path(path);
	if std::fs::write(&part_path, data).is_ok() {
		let _ = std::fs::rename(&part_path, path);
	}
}

fn open_file_viewer(app: &SharedApp, file: &AttachFile, content: &gtk::Widget) {
	let parent = app.borrow().window.clone();
	let window = gtk::Window::new();
	window.set_title(Some(&format!("ファイル {} ({})", file.id, file.mimetype)));
	window.set_transient_for(Some(&parent));
	window.set_modal(true);
	window.set_default_size(900, 700);

	let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
	let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
	toolbar.set_margin_start(8);
	toolbar.set_margin_end(8);
	toolbar.set_margin_top(8);
	toolbar.set_margin_bottom(8);
	let save_button = gtk::Button::with_label("保存");
	let open_button = gtk::Button::with_label("既定のアプリで開く");
	pack_start(&toolbar, &save_button, false, false, 0);
	pack_start(&toolbar, &open_button, false, false, 0);
	pack_start(&vbox, &toolbar, false, false, 0);
	pack_start(&vbox, content, true, true, 0);
	//ビュワーもPLATEに載せてテーマを適用する
	let plate = plate::Plate::new(gtk::Orientation::Vertical, 0);
	plate.set_use_custom_background(false);
	plate.set_margin_start(10);
	plate.set_margin_end(10);
	plate.set_margin_top(10);
	plate.set_margin_bottom(10);
	vbox.set_vexpand(true);
	pack_start(plate.upcast_ref::<gtk::Box>(), &vbox, true, true, 0);
	window.set_child(Some(&plate));

	//保存: 保存先を選んで原本をダウンロードする
	let app_save = app.clone();
	let file_save = file.clone();
	let window_save = window.clone();
	save_button.connect_clicked(move |_| {
		let dialog = gtk::FileChooserNative::new(
			Some("ファイルを保存"),
			Some(&window_save),
			gtk::FileChooserAction::Save,
			Some("保存"),
			Some("キャンセル"),
		);
		dialog.set_current_name(&format!(
			"file-{}.{}",
			file_save.id,
			extension_from_mimetype(&file_save.mimetype)
		));
		let file_dialog = file_save.clone();
		let app_dialog = app_save.clone();
		dialog.connect_response(move |dialog, response| {
			if response == gtk::ResponseType::Accept {
				if let Some(path) = dialog.file().and_then(|file| file.path()) {
					//ダウンロード済みならコピーで済ませる
					match cached_viewer_path(&app_dialog.borrow().db.clone(), &file_dialog) {
						Some(cached) => {
							let _ = std::fs::copy(&cached, &path);
						}
						None => {
							download_file_to(file_dialog.url.clone(), path, |_| {});
						}
					}
				}
			}
			dialog.destroy();
		});
		dialog.show();
	});

	//既定のアプリで開く: 一時ファイルへ落としてOSに渡す
	let app_open = app.clone();
	let file_open = file.clone();
	let window_open = window.clone();
	open_button.connect_clicked(move |_| {
		//ダウンロード済みならそのまま開く
		if let Some(path) = cached_viewer_path(&app_open.borrow().db.clone(), &file_open) {
			let uri = format!("file://{}", path.display());
			gtk::show_uri(Some(&window_open), &uri, gdk::CURRENT_TIME);
			return;
		}
		let dir = net::cache_dir().join("viewer");
		if std::fs::create_dir_all(&dir).is_err() {
			return;
		}
		let path = viewer_temp_path(&file_open);
		let window_done = window_open.clone();
		let path_done = path.clone();
		download_to_cache(&app_open, &file_open, |_, _| {}, move |ok| {
			if ok {
				let uri = format!("file://{}", path_done.display());
				gtk::show_uri(Some(&window_done), &uri, gdk::CURRENT_TIME);
			}
		});
	});

	//モーダル中はジョブ・イベント処理を止める既存の仕組みに乗せる
	let modal_depth = app.borrow().modal_depth.clone();
	modal_depth.set(modal_depth.get() + 1);
	window.connect_close_request(move |_| {
		modal_depth.set(modal_depth.get() - 1);
		glib::Propagation::Proceed
	});
	window.present();
}

//画像ビュワー。マウスドラッグで移動、ホイールで拡大縮小、
//ダブルクリックでフィット表示へ戻す
//Pictureへアニメーション(GIF等)を再生する。ウィジェットが消えたら止まる
//GIFをファイルから少しずつ読んで再生する。一気にメモリへ読まない
struct GifStreamPlayer {
	path: std::path::PathBuf,
	max_size: Option<(i32, i32)>,
	loader: gdk_pixbuf::PixbufLoader,
	iter: Option<gdk_pixbuf::PixbufAnimationIter>,
	file: Option<std::fs::File>,
	eof: bool,
	last_frame_at: std::time::Instant,
}

impl GifStreamPlayer {
	fn new(path: std::path::PathBuf, max_size: Option<(i32, i32)>) -> GifStreamPlayer {
		let mut player = GifStreamPlayer {
			path,
			max_size,
			loader: gdk_pixbuf::PixbufLoader::new(),
			iter: None,
			file: None,
			eof: false,
			last_frame_at: std::time::Instant::now(),
		};
		player.restart();
		player
	}

	fn restart(&mut self) {
		use gdk_pixbuf::prelude::PixbufLoaderExt;
		//closeせずに捨てると警告が出る
		let _ = self.loader.close();
		self.loader = gdk_pixbuf::PixbufLoader::new();
		if let Some((max_width, max_height)) = self.max_size {
			self.loader
				.connect_size_prepared(move |loader, width, height| {
					if width > max_width || height > max_height {
						let ratio = f64::min(
							max_width as f64 / width as f64,
							max_height as f64 / height as f64,
						);
						loader.set_size(
							((width as f64 * ratio) as i32).max(1),
							((height as f64 * ratio) as i32).max(1),
						);
					}
				});
		}
		self.iter = None;
		self.file = std::fs::File::open(&self.path).ok();
		self.eof = self.file.is_none();
		self.last_frame_at = std::time::Instant::now();
	}

	//少し読んで進め、表示すべきフレームがあれば返す
	fn tick(&mut self) -> Option<gdk_pixbuf::Pixbuf> {
		use gdk_pixbuf::prelude::{PixbufAnimationExt, PixbufLoaderExt};
		use std::io::Read;
		if self.eof == false {
			if let Some(file) = &mut self.file {
				let mut buf = vec![0u8; 256 * 1024];
				match file.read(&mut buf) {
					Ok(0) => {
						self.eof = true;
						let _ = self.loader.close();
					}
					Ok(count) => {
						if self.loader.write(&buf[..count]).is_err() {
							self.eof = true;
							let _ = self.loader.close();
						}
					}
					Err(_) => self.eof = true,
				}
			}
		}
		if self.iter.is_none() {
			if let Some(animation) = self.loader.animation() {
				if animation.is_static_image() == false {
					self.iter =
						Some(animation.iter(Some(std::time::SystemTime::now())));
					self.last_frame_at = std::time::Instant::now();
					return self.iter.as_ref().map(|iter| iter.pixbuf());
				}
			}
			return None;
		}
		let iter = self.iter.as_ref()?;
		if iter.advance(std::time::SystemTime::now()) {
			self.last_frame_at = std::time::Instant::now();
			return Some(iter.pixbuf());
		}
		//読み終わって最後のフレームの表示時間が過ぎたら最初へ戻る
		if self.eof {
			let delay = iter
				.delay_time()
				.unwrap_or(Duration::from_millis(100));
			if self.last_frame_at.elapsed() >= delay {
				self.restart();
			}
		}
		None
	}
}

impl Drop for GifStreamPlayer {
	fn drop(&mut self) {
		use gdk_pixbuf::prelude::PixbufLoaderExt;
		let _ = self.loader.close();
	}
}

//スクロール領域の表示範囲に入っているか。is_mappedだけでは
//表示範囲外の行もmappedのままなので、履歴にGIFが溜まると
//見えていない分までデコードし続けてしまう
fn picture_in_viewport(picture: &gtk::Picture) -> bool {
	if picture.is_mapped() == false {
		return false;
	}
	let mut parent = picture.parent();
	while let Some(widget) = parent {
		if let Ok(scroll) = widget.clone().downcast::<gtk::ScrolledWindow>() {
			let bounds = match picture.compute_bounds(&scroll) {
				Some(bounds) => bounds,
				None => return false,
			};
			//boundsはスクロール領域から見た座標(表示範囲が原点)なので、
			//領域の大きさと重なっているかで判定する
			return bounds.x() + bounds.width() > 0.0
				&& bounds.x() < scroll.width() as f32
				&& bounds.y() + bounds.height() > 0.0
				&& bounds.y() < scroll.height() as f32;
		}
		parent = widget.parent();
	}
	true
}

//PictureへGIFをストリーミング再生する。ウィジェットが消えたら止まる
fn animate_picture(
	picture: &gtk::Picture,
	path: &std::path::Path,
	max_width: i32,
	max_height: i32,
) {
	//デコードは別スレッドでやる。GUIスレッドでやると、GIFのある場所を
	//スクロールで通過するたびにフレームのデコードで引っかかる
	use std::sync::atomic::{AtomicBool, Ordering};
	use std::sync::mpsc::sync_channel;
	let visible = std::sync::Arc::new(AtomicBool::new(false));
	let alive = std::sync::Arc::new(AtomicBool::new(true));
	let (sender, receiver) = sync_channel::<(Vec<u8>, i32, i32, i32, bool)>(1);
	{
		let visible = visible.clone();
		let alive = alive.clone();
		let path = path.to_path_buf();
		std::thread::spawn(move || {
			let mut player =
				GifStreamPlayer::new(path, Some((max_width, max_height)));
			while alive.load(Ordering::Relaxed) {
				if visible.load(Ordering::Relaxed) {
					if let Some(frame) = player.tick() {
						//GUI側が受け取りきれていない分は捨てる(溜めない)
						//Pixbuf自体はスレッド間を渡せないので画素だけ渡す
						let data = (
							frame.read_pixel_bytes().to_vec(),
							frame.width(),
							frame.height(),
							frame.rowstride(),
							frame.has_alpha(),
						);
						let _ = sender.try_send(data);
					}
				}
				std::thread::sleep(Duration::from_millis(33));
			}
		});
	}
	let picture_weak = picture.downgrade();
	glib::timeout_add_local(Duration::from_millis(33), move || {
		let picture = match picture_weak.upgrade() {
			Some(picture) => picture,
			None => {
				alive.store(false, Ordering::Relaxed);
				return glib::ControlFlow::Break;
			}
		};
		//画面外のGIFはデコードしない(遷移や履歴で溜まると重くなる)
		visible.store(picture_in_viewport(&picture), Ordering::Relaxed);
		let mut latest = None;
		while let Ok(frame) = receiver.try_recv() {
			latest = Some(frame);
		}
		if let Some((data, width, height, rowstride, has_alpha)) = latest {
			let frame = gdk_pixbuf::Pixbuf::from_bytes(
				&glib::Bytes::from(&data),
				gdk_pixbuf::Colorspace::Rgb,
				has_alpha,
				8,
				width,
				height,
				rowstride,
			);
			picture.set_pixbuf(Some(&frame));
		}
		glib::ControlFlow::Continue
	});
}

//表示サイズへ縮小しながらデコードするローダー
fn scaled_pixbuf_loader(
	max_width: i32,
	max_height: i32,
) -> gdk_pixbuf::PixbufLoader {
	use gdk_pixbuf::prelude::PixbufLoaderExt;
	let loader = gdk_pixbuf::PixbufLoader::new();
	loader.connect_size_prepared(move |loader, width, height| {
		if width > max_width || height > max_height {
			let ratio = f64::min(
				max_width as f64 / width as f64,
				max_height as f64 / height as f64,
			);
			loader.set_size(
				((width as f64 * ratio) as i32).max(1),
				((height as f64 * ratio) as i32).max(1),
			);
		}
	});
	loader
}

//静止画ファイルを少しずつ読んで、表示サイズへ縮小しながら
//デコードする。原本(最大1GiB)を一気にメモリへ読まない
fn decode_image_file_scaled(
	path: &std::path::Path,
	max_width: i32,
	max_height: i32,
) -> Option<gdk_pixbuf::Pixbuf> {
	use gdk_pixbuf::prelude::PixbufLoaderExt;
	use std::io::Read;
	let mut file = std::fs::File::open(path).ok()?;
	let loader = scaled_pixbuf_loader(max_width, max_height);
	let mut buf = vec![0u8; 256 * 1024];
	loop {
		match file.read(&mut buf) {
			Ok(0) => break,
			Ok(count) => {
				if loader.write(&buf[..count]).is_err() {
					let _ = loader.close();
					return None;
				}
			}
			Err(_) => {
				let _ = loader.close();
				return None;
			}
		}
	}
	if loader.close().is_err() {
		return None;
	}
	loader.pixbuf()
}

//キャッシュ済み原本を原寸でデコードする(ビュワー用)
fn load_full_image(
	file: &AttachFile,
) -> Option<(gdk_pixbuf::Pixbuf, Option<std::path::PathBuf>)> {
	let path = viewer_temp_path(file);
	decode_full_image_file(&path)
		.map(|(pixbuf, is_gif)| (pixbuf, if is_gif { Some(path) } else { None }))
}

//原本ファイルを原寸でデコードする。GIFかどうかも返す
fn decode_full_image_file(
	path: &std::path::Path,
) -> Option<(gdk_pixbuf::Pixbuf, bool)> {
	use gdk_pixbuf::prelude::PixbufLoaderExt;
	use std::io::Read;
	let mut file_handle = std::fs::File::open(path).ok()?;
	let mut header = [0u8; 6];
	let header_len = file_handle.read(&mut header).ok()?;
	let is_gif = header_len >= 4 && &header[..4] == b"GIF8";
	let loader = gdk_pixbuf::PixbufLoader::new();
	let _ = loader.write(&header[..header_len]);
	let mut buf = vec![0u8; 256 * 1024];
	loop {
		//GIFは先頭フレームだけ取り出して、あとはストリーミング再生に任せる。
		//静止画で同じことをすると、PixbufLoaderはヘッダーが読めた時点で
		//pixbufを返すので、途中までしかデコードされていない画像
		//(残りが灰色一色)になってしまう。静止画は最後まで読む
		if is_gif {
			if let Some(pixbuf) = loader.pixbuf() {
				let _ = loader.close();
				return Some((pixbuf, true));
			}
		}
		match file_handle.read(&mut buf) {
			Ok(0) => {
				let _ = loader.close();
				return loader.pixbuf().map(|pixbuf| (pixbuf, is_gif));
			}
			Ok(count) => {
				if loader.write(&buf[..count]).is_err() {
					let _ = loader.close();
					return None;
				}
			}
			Err(_) => {
				let _ = loader.close();
				return None;
			}
		}
	}
}

fn open_image_viewer(
	app: &SharedApp,
	file: &AttachFile,
	pixbuf: &gdk_pixbuf::Pixbuf,
	animation: Option<std::path::PathBuf>,
) {
	#[derive(Clone, Copy)]
	struct ViewState {
		scale: f64,
		offset_x: f64,
		offset_y: f64,
		drag_start_offset: (f64, f64),
		pointer: (f64, f64),
	}
	let state = Rc::new(Cell::new(ViewState {
		scale: 0.0,
		offset_x: 0.0,
		offset_y: 0.0,
		drag_start_offset: (0.0, 0.0),
		pointer: (0.0, 0.0),
	}));
	let area = gtk::DrawingArea::new();
	area.set_hexpand(true);
	area.set_vexpand(true);

	//GIFはファイルからストリーミング再生し、現在フレームを差し替えながら描く
	let current_frame = Rc::new(RefCell::new(pixbuf.clone()));
	if let Some(path) = &animation {
		let player = Rc::new(RefCell::new(GifStreamPlayer::new(path.clone(), None)));
		let frame_tick = current_frame.clone();
		let area_weak = area.downgrade();
		glib::timeout_add_local(Duration::from_millis(33), move || {
			let area = match area_weak.upgrade() {
				Some(area) => area,
				None => return glib::ControlFlow::Break,
			};
			if let Some(frame) = player.borrow_mut().tick() {
				*frame_tick.borrow_mut() = frame;
				area.queue_draw();
			}
			glib::ControlFlow::Continue
		});
	}
	let pixbuf_draw = pixbuf.clone();
	let frame_draw = current_frame.clone();
	let state_draw = state.clone();
	area.set_draw_func(move |_, cr, width, height| {
		let mut view = state_draw.get();
		if view.scale == 0.0 {
			//初回は全体が収まる倍率で中央に置く
			view.scale = f64::min(
				width as f64 / pixbuf_draw.width() as f64,
				height as f64 / pixbuf_draw.height() as f64,
			);
			view.offset_x = (width as f64 - pixbuf_draw.width() as f64 * view.scale) / 2.0;
			view.offset_y = (height as f64 - pixbuf_draw.height() as f64 * view.scale) / 2.0;
			state_draw.set(view);
		}
		//背景
		cr.set_source_rgb(0.15, 0.15, 0.15);
		let _ = cr.paint();
		cr.translate(view.offset_x, view.offset_y);
		cr.scale(view.scale, view.scale);
		cr.set_source_pixbuf(&frame_draw.borrow(), 0.0, 0.0);
		cr.source().set_filter(if view.scale >= 2.0 {
			cairo::Filter::Nearest
		} else {
			cairo::Filter::Bilinear
		});
		let _ = cr.paint();
	});

	//ドラッグで移動
	let drag = gtk::GestureDrag::new();
	let state_drag = state.clone();
	drag.connect_drag_begin(move |_, _, _| {
		let mut view = state_drag.get();
		view.drag_start_offset = (view.offset_x, view.offset_y);
		state_drag.set(view);
	});
	let state_drag = state.clone();
	let area_drag = area.clone();
	drag.connect_drag_update(move |_, dx, dy| {
		let mut view = state_drag.get();
		view.offset_x = view.drag_start_offset.0 + dx;
		view.offset_y = view.drag_start_offset.1 + dy;
		state_drag.set(view);
		area_drag.queue_draw();
	});
	area.add_controller(drag);

	//ポインタ位置を覚えてホイール拡大の中心にする
	let motion = gtk::EventControllerMotion::new();
	let state_motion = state.clone();
	motion.connect_motion(move |_, x, y| {
		let mut view = state_motion.get();
		view.pointer = (x, y);
		state_motion.set(view);
	});
	area.add_controller(motion);

	let scroll = gtk::EventControllerScroll::new(
		gtk::EventControllerScrollFlags::VERTICAL,
	);
	let state_scroll = state.clone();
	let area_scroll = area.clone();
	scroll.connect_scroll(move |_, _, dy| {
		let mut view = state_scroll.get();
		if view.scale == 0.0 {
			return glib::Propagation::Proceed;
		}
		let factor = (-dy * 0.1).exp();
		let new_scale = (view.scale * factor).clamp(0.01, 64.0);
		//ポインタ位置の画像上の点が動かないように寄せる
		let ratio = new_scale / view.scale;
		view.offset_x = view.pointer.0 - (view.pointer.0 - view.offset_x) * ratio;
		view.offset_y = view.pointer.1 - (view.pointer.1 - view.offset_y) * ratio;
		view.scale = new_scale;
		state_scroll.set(view);
		area_scroll.queue_draw();
		glib::Propagation::Stop
	});
	area.add_controller(scroll);

	//ダブルクリックでフィットへ戻す
	let click = gtk::GestureClick::new();
	let state_click = state.clone();
	let area_click = area.clone();
	click.connect_released(move |_, n_press, _, _| {
		if n_press == 2 {
			let mut view = state_click.get();
			view.scale = 0.0;
			state_click.set(view);
			area_click.queue_draw();
		}
	});
	area.add_controller(click);

	open_file_viewer(app, file, &area.upcast::<gtk::Widget>());
}

//添付ファイル1件分の表示部品。画像は取得して表示し、それ以外はリンクにする
fn build_attach_widget(app: &SharedApp, file: &AttachFile) -> gtk::Widget {
	let is_video = file.mimetype.starts_with("video/");
	let is_image = (file.mimetype.starts_with("image/") || is_video)
		&& file.url.is_empty() == false;
	if is_image {
		enum ImageState {
			Ready(gdk_pixbuf::Pixbuf),
			Failed,
			Loading,
		}
		let state = {
			let mut borrowed = app.borrow_mut();
			match borrowed.file_image_cache.get(&file.id) {
				Some(Some(pixbuf)) => ImageState::Ready(pixbuf.clone()),
				Some(None) => ImageState::Failed,
				None => {
					if borrowed.file_image_fetching.contains(&file.id) == false {
						borrowed.file_image_fetching.insert(file.id);
						let sender = borrowed.job_sender.clone();
						let db = borrowed.db.clone();
						let file_id = file.id;
						let mimetype = file.mimetype.clone();
						let url = file.url.clone();
						let cache_path = viewer_temp_path(file);
						std::thread::spawn(move || {
							let data: Option<FileImageData> = if is_video {
								//サムネPNGをキャッシュし、次回はffmpegもダウンロードもしない
								let thumb_path = net::cache_dir()
									.join("thumb")
									.join(format!("file-{}.png", file_id));
								match db.cache_thumb_path(file_id).and_then(|path| std::fs::read(path).ok()) {
									Some(data) if data.is_empty() == false => {
										Some(FileImageData::Bytes(data))
									}
									_ => {
										//サムネのためだけに動画全体(最大1GiB)を落とさない。
										//本体がキャッシュにあればそれを使い、無ければ
										//ffmpegにURLを直接読ませる(Rangeで必要な分だけ)。
										//それも駄目なら16MiB以下の動画だけ落として取る
										let cached = db.cache_file_path(file_id).is_some()
											|| std::fs::metadata(&cache_path)
											.map(|metadata| metadata.len() > 0)
											.unwrap_or(false);
										let frame = if cached {
											video_frame_png_bytes(
												&cache_path.to_string_lossy(),
											)
										} else {
											match video_frame_png_bytes(&url) {
												Some(frame) => Some(frame),
												None => {
													if let Some(dir) = cache_path.parent() {
														let _ =
															std::fs::create_dir_all(dir);
													}
													let part_path =
														unique_temp_path(&cache_path);
													let downloaded =
														net::http_download_url_to_file_limited(
															&url,
															&part_path,
															&|_, _| {},
															Some(16 * 1024 * 1024),
														);
													let ready = downloaded
														&& std::fs::rename(
															&part_path,
															&cache_path,
														)
														.is_ok();
													if ready == false {
														let _ = std::fs::remove_file(
															&part_path,
														);
													}
													if ready {
														video_frame_png_bytes(
															&cache_path.to_string_lossy(),
														)
													} else {
														None
													}
												}
											}
										};
										if let Some(frame) = &frame {
											write_cache_file(&thumb_path, frame);
											db.cache_thumb_record(file_id, &thumb_path);
										}
										frame.map(FileImageData::Bytes)
									}
								}
							} else {
								//添付画像もキャッシュし、次回はダウンロードしない。
								//16MiBを超える画像・GIFもプレビューできるよう、
								//上限なしのストリーミングでキャッシュへ落とす。
								//GIFは一気にメモリへ読まずパスだけ返す
								let cached = db.cache_file_path(file_id).is_some()
									|| std::fs::metadata(&cache_path)
									.map(|metadata| metadata.len() > 0)
									.unwrap_or(false);
								let ready = if cached {
									db.cache_file_record(file_id, &mimetype, &cache_path);
									true
								} else {
									if let Some(dir) = cache_path.parent() {
										let _ = std::fs::create_dir_all(dir);
									}
									let part_path = unique_temp_path(&cache_path);
									let downloaded = net::http_download_url_to_file(
										&url,
										&part_path,
										&|_, _| {},
									);
									let ok = downloaded
										&& std::fs::rename(&part_path, &cache_path).is_ok();
									if ok {
										db.cache_file_record(file_id, &mimetype, &cache_path);
									} else {
										let _ = std::fs::remove_file(&part_path);
									}
									ok
								};
								if ready == false {
									None
								} else {
									use std::io::Read;
									let mut header = [0u8; 4];
									let is_gif = std::fs::File::open(&cache_path)
										.and_then(|mut file| file.read(&mut header))
										.map(|count| count >= 4 && &header == b"GIF8")
										.unwrap_or(false);
									if is_gif {
										Some(FileImageData::GifPath(cache_path.clone()))
									} else {
										Some(FileImageData::ImagePath(cache_path.clone()))
									}
								}
							};
							let _ = sender.send(Job::FileImage(file_id, data));
						});
					}
					ImageState::Loading
				}
			}
		};
		match state {
			ImageState::Ready(pixbuf) => {
				let scaled = scale_attach_pixbuf(&pixbuf);
				//GtkImageはpixel_sizeで正方形になるため、比率どおりの
				//大きさになるPictureを使う。テクスチャはキャッシュして
				//遷移ごとの再生成を防ぐ
				let texture = {
					let mut borrowed = app.borrow_mut();
					borrowed
						.file_texture_cache
						.entry(file.id)
						.or_insert_with(|| gdk::Texture::for_pixbuf(&scaled))
						.clone()
				};
				let image = gtk::Picture::for_paintable(&texture);
				image.set_content_fit(gtk::ContentFit::Contain);
				image.set_can_shrink(true);
				image.set_size_request(scaled.width(), scaled.height());
				image.set_halign(gtk::Align::Start);
				image.set_valign(gtk::Align::Start);
				image.set_tooltip_text(Some(&file.url));
				//クリックでアプリ内ビュワーを開く
				//GIF等はアニメーション再生する
				let animation = app
					.borrow()
					.file_animation_cache
					.get(&file.id)
					.cloned();
				if let Some(animation) = &animation {
					animate_picture(
						&image,
						animation,
						ATTACH_IMAGE_MAX_WIDTH,
						ATTACH_IMAGE_MAX_HEIGHT,
					);
				}
				let app_viewer = app.clone();
				let file_viewer = file.clone();
				let pixbuf_viewer = pixbuf.clone();
				let click = gtk::GestureClick::new();
				click.connect_released(move |_, _, _, _| {
					if is_video {
						open_video_viewer(&app_viewer, &file_viewer);
					} else {
						//プレビューは縮小済みなので、ビュワーはキャッシュから原寸で読む
						let (full_pixbuf, full_animation) =
							load_full_image(&file_viewer)
								.unwrap_or_else(|| (pixbuf_viewer.clone(), animation.clone()));
						open_image_viewer(
							&app_viewer,
							&file_viewer,
							&full_pixbuf,
							full_animation,
						);
					}
				});
				image.add_controller(click);
				//クリックできる場所は指カーソルにする
				image.set_cursor_from_name(Some("pointer"));
				if is_video {
					//再生マークを重ねる
					let overlay = gtk::Overlay::new();
					overlay.set_halign(gtk::Align::Start);
					overlay.set_valign(gtk::Align::Start);
					overlay.set_child(Some(&image));
					let play_label = gtk::Label::new(Some("▶"));
					play_label.set_widget_name("video-play-mark");
					play_label.set_halign(gtk::Align::Center);
					play_label.set_valign(gtk::Align::Center);
					play_label.set_can_target(false);
					overlay.add_overlay(&play_label);
					return overlay.upcast::<gtk::Widget>();
				}
				return image.upcast::<gtk::Widget>();
			}
			ImageState::Loading => {
				let label = gtk::Label::new(Some(if is_video {
					"🎬 動画を読み込み中…"
				} else {
					"🖼 画像を読み込み中…"
				}));
				label.set_halign(gtk::Align::Start);
				return label.upcast::<gtk::Widget>();
			}
			ImageState::Failed => {}
		}
	}

	//画像以外は先頭バイトを取得し、テキストは先頭数行、
	//バイナリは大文字16進数をリンクの上に出す
	let head_text = if file.url.is_empty() == false {
		let mut borrowed = app.borrow_mut();
		match borrowed.file_head_cache.get(&file.id) {
			Some(Some(data)) => {
				text_preview_bytes(data).or_else(|| hex_preview_bytes(data))
			}
			Some(None) => None,
			None => {
				if borrowed.file_head_fetching.contains(&file.id) == false {
					borrowed.file_head_fetching.insert(file.id);
					let sender = borrowed.job_sender.clone();
					let file_id = file.id;
					let url = file.url.clone();
					std::thread::spawn(move || {
						let data = net::http_get_url_head(&url, 512);
						let _ = sender.send(Job::FileHead(file_id, data));
					});
				}
				None
			}
		}
	} else {
		None
	};

	//画像以外(と画像取得失敗時)はリンク表示
	let label = gtk::Label::new(None);
	label.set_halign(gtk::Align::Start);
	label.set_wrap(true);
	label.set_wrap_mode(pango::WrapMode::WordChar);
	make_label_selectable(&label, app);
	let text = format!("📎 ファイル ({})", file.mimetype);
	if file.url.is_empty() {
		set_selectable_label_text(&label, &text);
	} else {
		set_selectable_label_markup(
			&label,
			&format!(
				"<a href=\"{}\">{}</a>",
				glib::markup_escape_text(&file.url),
				glib::markup_escape_text(&text)
			),
		);
		let window_weak = app.borrow().window.downgrade();
		label.connect_activate_link(move |_, uri| {
			if let Some(window) = window_weak.upgrade() {
				gtk::show_uri(Some(&window), uri, gdk::CURRENT_TIME);
			}
			glib::Propagation::Stop
		});
	}
	let widget = match head_text {
		Some(text) => {
			let vbox = gtk::Box::new(gtk::Orientation::Vertical, 2);
			let preview_label = gtk::Label::new(Some(&text));
			preview_label.set_widget_name("pending-file-preview-text");
			preview_label.set_halign(gtk::Align::Start);
			preview_label.set_xalign(0.0);
			pack_start(&vbox, &preview_label, false, false, 0);
			pack_start(&vbox, &label, false, false, 0);
			vbox.upcast::<gtk::Widget>()
		}
		None => label.upcast::<gtk::Widget>(),
	};
	//クリック判定が横に伸びないよう内容幅に留める
	widget.set_halign(gtk::Align::Start);
	if file.url.is_empty() == false {
		widget.set_cursor_from_name(Some("pointer"));
	}
	//クリックでアプリ内ビュワーを開く(動画/バイナリ・テキスト)
	if file.url.is_empty() == false {
		let app_viewer = app.clone();
		let file_viewer = file.clone();
		let click = gtk::GestureClick::new();
		click.connect_released(move |_, _, _, _| {
			if file_viewer.mimetype.starts_with("video/") {
				open_video_viewer(&app_viewer, &file_viewer);
			} else {
				open_binary_viewer(&app_viewer, &file_viewer);
			}
		});
		widget.add_controller(click);
	}
	widget
}

//行の添付表示を作り直す(画像取得完了時)
fn refresh_row_files(app: &SharedApp, row_index: usize) {
	let (file_list, file_box) = {
		let borrowed = app.borrow();
		match borrowed.rows.get(row_index) {
			Some(row) => (row.file_list.clone(), row.file_box.clone()),
			None => return,
		}
	};
	for child in children_of(&file_box) {
		file_box.remove(&child);
	}
	for file in &file_list {
		let widget = build_attach_widget(app, file);
		pack_start(&file_box, &widget, false, false, 0);
	}
}

//自分宛メンションの行にCSSクラスを付け外しする(背景はプライマリカラー)。
//判定はサーバーのMENTION_LIST参照で、本文は見ない。
//自分のメッセージで自分にメンションした場合も対象にする
fn refresh_mention_highlight(row: &MessageRow, self_user_id: i64) {
	let mentioned = mention::is_mentioned(&row.mention_id_list, self_user_id);
	if mentioned {
		row.row.add_css_class("message-mentioned");
	} else {
		row.row.remove_css_class("message-mentioned");
	}
}

fn make_message_row(
	app: &SharedApp,
	message_id: i64,
	user_id: i64,
	text: &str,
	create_at: &str,
	dummy_token: i64,
	file_list: Vec<AttachFile>,
	mention_id_list: Vec<i64>,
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
	separator.set_visible(false);
	let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 12);
	let vbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
	let head = gtk::Label::new(Some(&head_text));
	head.set_halign(gtk::Align::Start);
	head.set_ellipsize(pango::EllipsizeMode::End);
	make_label_selectable(&head, app);
	//本文はTextView。:ID:絵文字を画像として文章中へ入れるため。
	//編集不可・カーソルなしで、選択とコピーはできる
	let body = gtk::TextView::new();
	body.set_widget_name("message-body");
	body.set_editable(false);
	body.set_cursor_visible(false);
	//空白の無い長文・長いURLでも途中で折り返す
	body.set_wrap_mode(gtk::WrapMode::WordChar);
	body.set_hexpand(true);
	let body_link_list: MessageLinkList =
		Rc::new(RefCell::new(Vec::new()));
	let missing_list = render_message_body(&body, &body_link_list, text);
	for id in missing_list {
		ensure_emoji_image(app, id);
		emoji_animation_request(app, id);
	}
	//リンク部分のクリックでブラウザを開く
	let window_weak = app.borrow().window.downgrade();
	let link_list_click = body_link_list.clone();
	let body_click = gtk::GestureClick::new();
	let body_weak = body.downgrade();
	body_click.connect_released(move |_, _, x, y| {
		let body = match body_weak.upgrade() {
			Some(body) => body,
			None => return,
		};
		//選択中(ドラッグで選択した直後)は開かない
		if body.buffer().selection_bounds().is_some() {
			return;
		}
		let (buffer_x, buffer_y) =
			body.window_to_buffer_coords(gtk::TextWindowType::Widget, x as i32, y as i32);
		if let Some(iter) = body.iter_at_location(buffer_x, buffer_y) {
			let offset = iter.offset();
			for (start, end, url) in link_list_click.borrow().iter() {
				if offset >= *start && offset < *end {
					if let Some(window) = window_weak.upgrade() {
						gtk::show_uri(Some(&window), url, gdk::CURRENT_TIME);
					}
					break;
				}
			}
		}
	});
	body.add_controller(body_click);
	if text.is_empty() {
		body.set_visible(false);
	}
	let file_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
	file_box.set_halign(gtk::Align::Start);
	for file in &file_list {
		let widget = build_attach_widget(app, file);
		pack_start(&file_box, &widget, false, false, 0);
	}
	pack_start(&vbox, &head, false, false, 0);
	pack_start(&vbox, &body, false, false, 0);
	pack_start(&vbox, &file_box, false, false, 0);
	let icon = make_icon_image(&pixbuf);
	icon.set_valign(gtk::Align::Start);
	pack_start(&hbox, &icon, false, false, 0);
	pack_start(&hbox, &vbox, true, true, 0);
	hbox.set_margin_start(14);
	hbox.set_margin_end(14);
	hbox.set_margin_top(7);
	hbox.set_margin_bottom(7);
	let outer_vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
	pack_start(&outer_vbox, &separator, false, false, 0);
	pack_start(&outer_vbox, &hbox, false, false, 0);
	row.set_child(Some(&outer_vbox));
	if dummy_token != 0 {
		row.set_opacity(0.45);
	}
	//右クリックメニュー(自分の本物行のみ)
	let app_clone = app.clone();
	let row_clone = row.clone();
	let press_controller = gtk::EventControllerLegacy::new();
	//選択可能ラベル自身の右クリックメニュー(Cut/Copy等)より先に拾う
	press_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
	press_controller.connect_event(move |_, event| {
		let is_right_press = event.event_type() == gdk::EventType::ButtonPress
			&& event
				.downcast_ref::<gdk::ButtonEvent>()
				.map(|button_event| button_event.button() == 3)
				.unwrap_or(false);
		if is_right_press {
			let (message_id, is_own, is_dummy, edit_pending) = {
				let borrowed = app_clone.borrow();
				match borrowed.rows.iter().find(|r| r.row == row_clone) {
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
				let (x, y) = event.position().unwrap_or((0.0, 0.0));
				//座標はサーフェス座標なので、行のローカル座標へ直す
				let pointing = row_clone
					.root()
					.and_then(|root| root.downcast::<gtk::Window>().ok())
					.and_then(|root_widget| {
						root_widget.translate_coordinates(&row_clone, x, y)
					})
					.map(|(local_x, local_y)| {
						gdk::Rectangle::new(local_x as i32, local_y as i32, 1, 1)
					});
				let app_edit = app_clone.clone();
				let app_delete = app_clone.clone();
				show_popover_menu(
					&row_clone,
					pointing,
					vec![
						(
							"編集",
							true,
							Box::new(move || start_editing_message(&app_edit, message_id))
								as Box<dyn Fn()>,
						),
						(
							"削除",
							true,
							Box::new(move || delete_message(&app_delete, message_id))
								as Box<dyn Fn()>,
						),
					],
				);
			}
			return glib::Propagation::Stop;
		}
		glib::Propagation::Proceed
	});
	row.add_controller(press_controller);
	let message_row = MessageRow {
		message_id,
		user_id,
		text: text.to_string(),
		create_at: create_at.to_string(),
		row,
		separator,
		date_text: row_date_text(create_at, dummy_token),
		head,
		body,
		body_link_list,
		file_list,
		mention_id_list,
		file_box,
		icon,
		dummy_token,
		edit_pending: false,
	};
	refresh_mention_highlight(&message_row, app.borrow().self_user_id);
	message_row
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

//今見えている先頭の行をアンカーとして覚える。行の高さが変わる処理の前に呼ぶ。
//upperの増分方式は割り当て確定のタイミングでずれるため、行そのものを基準にする
fn capture_scroll_anchor(app: &SharedApp) -> u64 {
	let mut borrowed = app.borrow_mut();
	borrowed.scroll_anchor_generation += 1;
	let generation = borrowed.scroll_anchor_generation;
	let adjustment = borrowed.msg_scroll.vadjustment();
	let value = adjustment.value();
	let msg_list = borrowed.msg_list.clone();
	let anchor = borrowed.rows.iter().find_map(|row| {
		let (_, y) = row.row.translate_coordinates(&msg_list, 0.0, 0.0)?;
		let height = row.row.height() as f64;
		if y + height > value {
			Some((row.row.clone(), y - value, generation))
		} else {
			None
		}
	});
	*borrowed.pending_scroll_anchor.borrow_mut() = anchor;
	generation
}

fn set_scroll_anchor(app: &SharedApp, row: gtk::ListBoxRow, offset: f64) -> u64 {
	let mut borrowed = app.borrow_mut();
	borrowed.scroll_anchor_generation += 1;
	let generation = borrowed.scroll_anchor_generation;
	*borrowed.pending_scroll_anchor.borrow_mut() = Some((row, offset, generation));
	generation
}

//高さが確定するまで数フレーム、アンカー行が捕捉時と同じ画面位置へ来るよう
//スクロール位置を合わせ直す。新しいアンカーが捕捉されていたら何もしない
fn schedule_scroll_anchor_restore(app: &SharedApp, generation: u64) {
	let app_anchor = app.clone();
	let mut remain = 10;
	glib::idle_add_local(move || {
		//set_valueでvalue-changedが同期発火し、そちらがborrow_mutするため、
		//borrowを保持したままset_valueしない
		let target = {
			let borrowed = app_anchor.borrow();
			let anchor = borrowed.pending_scroll_anchor.borrow();
			match anchor.as_ref() {
				Some((row, offset, anchor_generation))
					if *anchor_generation == generation =>
				{
					row.translate_coordinates(&borrowed.msg_list, 0.0, 0.0)
						.map(|(_, y)| {
							(borrowed.msg_scroll.vadjustment(), y - offset)
						})
				}
				_ => None,
			}
		};
		if let Some((adjustment, value)) = target {
			adjustment.set_value(value);
		}
		remain -= 1;
		if remain <= 0 {
			let borrowed = app_anchor.borrow();
			let mut anchor = borrowed.pending_scroll_anchor.borrow_mut();
			if matches!(anchor.as_ref(), Some((_, _, g)) if *g == generation) {
				*anchor = None;
			}
			glib::ControlFlow::Break
		} else {
			glib::ControlFlow::Continue
		}
	});
}

//日付が変わる境目にだけ区切りを出す。行の追加・削除のたびに呼び直す形で、
//履歴・新着・ページング・削除・ダミー差し替えのどの経路でも重複や欠けが出ない
fn recompute_date_separators(app: &App) {
	let mut previous_date: Option<&str> = None;
	for row in &app.rows {
		if row.date_text.is_empty() {
			row.separator.set_visible(false);
			continue;
		}
		if previous_date == Some(row.date_text.as_str()) {
			row.separator.set_visible(false);
		} else {
			let text = format!("----------{}----------", row.date_text);
			if row.separator.text().as_str() != text {
				set_selectable_label_text(&row.separator, &text);
			}
			row.separator.set_visible(true);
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
	*app.pending_scroll_anchor.borrow_mut() = None;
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
	let mention_id_list = parse_mention_id_list(message);
	{
		let borrowed = app.borrow();
		if borrowed.deleted_id_set.contains(&message_id) {
			return false;
		}
	}
	//既にある行(キャッシュ表示後の同期・編集後の単体取得)は
	//メンション一覧だけ最新へ差し替えて背景を付け直す
	{
		let mut borrowed = app.borrow_mut();
		let self_user_id = borrowed.self_user_id;
		let mut found = false;
		for row in borrowed.rows.iter_mut() {
			if row.dummy_token == 0 && row.message_id == message_id {
				found = true;
				if let Some(list) = &mention_id_list {
					row.mention_id_list = list.clone();
					refresh_mention_highlight(row, self_user_id);
				}
			}
		}
		if found {
			if borrowed.inserting_from_cache == false {
				if let Some(list) = &mention_id_list {
					borrowed
						.db
						.cache_message_update_mention_list(message_id, list);
				}
			}
			return false;
		}
	}
	app.borrow_mut().ensure_profile(user_id);
	//メンション先のUID表示のため、プロフィール取得を始める
	for mentioned_id in mention::mention_id_list(&text) {
		app.borrow_mut().ensure_profile(mentioned_id);
	}
	//保留中の編集通知があれば当てる
	let text = match app.borrow_mut().pending_update.remove(&message_id) {
		Some(new_text) => new_text,
		None => text,
	};
	let file_list = parse_attach_file_list(message);
	//メッセージキャッシュへ保存する(画面遷移で即表示するため)。
	//キャッシュから出した分は書き戻さない(遷移ごとの書き込み増幅を防ぐ)
	if app.borrow().inserting_from_cache == false {
		let room_id = value_i64(message.get("ROOM_ID"))
			.or(app.borrow().current_room_id);
		if let Some(room_id) = room_id {
			let cache_file_list: Vec<(i64, i64, &str, &str)> = file_list
				.iter()
				.map(|file| {
					(
						file.number,
						file.id,
						file.mimetype.as_str(),
						file.url.as_str(),
					)
				})
				.collect();
			app.borrow().db.cache_message_put(
				room_id,
				message_id,
				user_id,
				&text,
				&create_at,
				&cache_file_list,
				mention_id_list.as_deref().unwrap_or(&[]),
			);
		}
	}
	let row = make_message_row(
		app,
		message_id,
		user_id,
		&text,
		&create_at,
		0,
		file_list,
		mention_id_list.unwrap_or_default(),
	);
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

fn add_dummy_message(
	app: &SharedApp,
	room_id: i64,
	text: &str,
	file_name_list: &[String],
) -> i64 {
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
	let mut display_text = text.to_string();
	for name in file_name_list {
		if display_text.is_empty() == false {
			display_text.push('\n');
		}
		display_text.push_str(&format!("📎 {}", name));
	}
	let row = make_message_row(app, 0, self_user_id, &display_text, "", token, Vec::new(), Vec::new());
	{
		let mut borrowed = app.borrow_mut();
		borrowed.msg_list.append(&row.row);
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

//グループ内全部屋のACKを取る。失敗したら空(緑丸が出ないだけに留める)
fn fetch_group_ack_list(config: &Config, auth: &Auth, group_id: i64) -> Vec<AckEntry> {
	match chat_api(
		config,
		auth,
		"GET",
		&format!("/api/group/{}/ack", group_id),
		None,
	) {
		Ok(root) => parse_ack_list(&root),
		Err(_) => Vec::new(),
	}
}

//部屋1件のACKを取る。DM用。失敗したらNone
fn fetch_room_ack(config: &Config, auth: &Auth, room_id: i64) -> Option<AckEntry> {
	match chat_api(
		config,
		auth,
		"GET",
		&format!("/api/room/{}/ack", room_id),
		None,
	) {
		Ok(root) => root.get("ACK").and_then(parse_ack_entry),
		Err(_) => None,
	}
}

fn refresh_dm_list(app: &SharedApp) {
	spawn_job(app, |config, auth| {
		let result = chat_api(config, auth, "GET", "/api/dm", None);
		let mut ack_list = Vec::new();
		if let Ok(root) = &result {
			if let Some(array) = root.get("DM").and_then(|v| v.as_array()) {
				for item in array {
					if let Some(room_id) = value_i64(item.get("ROOM_ID")) {
						if let Some(entry) = fetch_room_ack(config, auth, room_id) {
							ack_list.push(entry);
						}
					}
				}
			}
		}
		Job::DmList(result, ack_list)
	});
}

fn refresh_group_list(app: &SharedApp) {
	spawn_job(app, |config, auth| {
		let result = chat_api(config, auth, "GET", "/api/group", None);
		let mut ack_map_list = Vec::new();
		if let Ok(root) = &result {
			if let Some(array) = root.get("GROUP_JOIN").and_then(|v| v.as_array()) {
				for item in array {
					if let Some(group_id) = item
						.get("GROUP")
						.and_then(|group| value_i64(group.get("ID")))
					{
						let ack_list = fetch_group_ack_list(config, auth, group_id);
						ack_map_list.push((group_id, ack_list));
					}
				}
			}
		}
		Job::GroupList(result, ack_map_list)
	});
}

fn refresh_room_list(app: &SharedApp, group_id: i64) {
	spawn_job(app, move |config, auth| {
		let result = chat_api(
			config,
			auth,
			"GET",
			&format!("/api/group/{}/room", group_id),
			None,
		);
		let ack_list = fetch_group_ack_list(config, auth, group_id);
		Job::RoomList(group_id, result, ack_list)
	});
}

//ACK一覧を未読状態へ反映する。group_idが有ればグループ未読集合も作り直す
fn apply_ack_list(app_state: &mut App, group_id: Option<i64>, ack_list: &[AckEntry]) {
	if let Some(group_id) = group_id {
		let mut unread_room_set = HashSet::new();
		for entry in ack_list {
			app_state.room_group_map.insert(entry.room_id, group_id);
			if entry.unread_count > 0 || entry.mention_unread_count > 0 {
				unread_room_set.insert(entry.room_id);
			}
		}
		app_state
			.group_unread_room_map
			.insert(group_id, unread_room_set);
	}
	for entry in ack_list {
		//開いている部屋は既読扱いのままにする
		if app_state.current_room_id == Some(entry.room_id) {
			continue;
		}
		if entry.unread_count > 0 {
			app_state
				.unread
				.insert(entry.room_id, entry.unread_count as i32);
		} else {
			app_state.unread.remove(&entry.room_id);
		}
	}
}

//部屋を全部既読にする。連投を避けるため同じ部屋は2秒間引く
fn post_room_ack(app: &SharedApp, room_id: i64) {
	{
		let mut borrowed = app.borrow_mut();
		if let Some((last_room_id, last_at)) = borrowed.ack_last_sent {
			if last_room_id == room_id
				&& last_at.elapsed() < std::time::Duration::from_secs(2)
			{
				return;
			}
		}
		borrowed.ack_last_sent = Some((room_id, std::time::Instant::now()));
		borrowed.unread.remove(&room_id);
		if let Some(group_id) = borrowed.room_group_map.get(&room_id).copied() {
			if let Some(set) = borrowed.group_unread_room_map.get_mut(&group_id) {
				set.remove(&room_id);
			}
		}
	}
	spawn_job(app, move |config, auth| {
		Job::AckUpdate(
			room_id,
			chat_api(
				config,
				auth,
				"POST",
				&format!("/api/room/{}/ack", room_id),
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
	//遡っていた位置が記録されていれば、そこへ戻る準備をする
	{
		let mut borrowed = app.borrow_mut();
		borrowed.restore_scroll = borrowed
			.db
			.history_scroll_get(room_id)
			.map(|(message_id, offset)| (room_id, message_id, offset as f64));
		if borrowed.restore_scroll.is_some() {
			borrowed.stick_to_bottom.set(false);
		}
	}
	//最後に開いていた部屋/DMを記録する
	{
		let borrowed = app.borrow();
		if borrowed.current_is_home {
			borrowed.db.history_dm_set(room_id);
		} else {
			borrowed
				.db
				.history_group_set(borrowed.current_group_id, room_id);
		}
	}
	//キャッシュがあれば先に表示し、最新取得は裏で同期する
	{
		let cached_list = app
			.borrow()
			.db
			.cache_message_list(room_id, HISTORY_LIMIT as i64);
		app.borrow_mut().inserting_from_cache = true;
		for cached in &cached_list {
			let file_array: Vec<Value> = cached
				.file_list
				.iter()
				.map(|file| {
					Value::Dict(vec![
						("ID".to_string(), Value::I64(file.file_id)),
						("NUMBER".to_string(), Value::I64(file.number)),
						(
							"MIMETYPE".to_string(),
							Value::String(file.mimetype.clone()),
						),
						("URL".to_string(), Value::String(file.url.clone())),
					])
				})
				.collect();
			let message = Value::Dict(vec![
				("ID".to_string(), Value::I64(cached.message_id)),
				("ROOM_ID".to_string(), Value::I64(room_id)),
				("USER_ID".to_string(), Value::I64(cached.user_id)),
				("TEXT".to_string(), Value::String(cached.text.clone())),
				(
					"CREATE_AT".to_string(),
					Value::String(cached.create_at.clone()),
				),
				("FILE".to_string(), Value::Array(file_array)),
				(
					"MENTION_LIST".to_string(),
					Value::Array(
						cached
							.mention_id_list
							.iter()
							.map(|user_id| Value::I64(*user_id))
							.collect(),
					),
				),
			]);
			insert_message_value(app, &message);
		}
		app.borrow_mut().inserting_from_cache = false;
		if cached_list.is_empty() == false {
			let mut borrowed = app.borrow_mut();
			borrowed.oldest_message_id = borrowed
				.rows
				.iter()
				.filter(|r| r.dummy_token == 0)
				.map(|r| r.message_id)
				.min();
		}
	}
	load_history(app, true);
	//部屋を開いたら全部既読にして緑丸を消す
	post_room_ack(app, room_id);
	{
		let borrowed = app.borrow();
		borrowed.rebuild_left_list();
		borrowed.rebuild_group_bar(app);
	}
}

fn format_size(size: u64) -> String {
	if size >= 1024 * 1024 * 1024 {
		format!("{:.1}GiB", size as f64 / (1024.0 * 1024.0 * 1024.0))
	} else if size >= 1024 * 1024 {
		format!("{:.1}MiB", size as f64 / (1024.0 * 1024.0))
	} else if size >= 1024 {
		format!("{:.1}KiB", size as f64 / 1024.0)
	} else {
		format!("{}B", size)
	}
}

//送信待ちタイルの大きさ(正方形)
const PENDING_TILE_SIZE: i32 = 104;

//文字の表示幅。全角は2、半角は1として数える
fn char_display_width(ch: char) -> usize {
	let code = ch as u32;
	if (0x1100..=0x115F).contains(&code)
		|| (0x2E80..=0xA4CF).contains(&code)
		|| (0xAC00..=0xD7A3).contains(&code)
		|| (0xF900..=0xFAFF).contains(&code)
		|| (0xFE30..=0xFE6F).contains(&code)
		|| (0xFF00..=0xFF60).contains(&code)
		|| (0x20000..=0x2FFFD).contains(&code)
	{
		2
	} else {
		1
	}
}

//ファイル名ラベル。タイル幅に収まらない場合は自動スクロールする
fn make_marquee_name_label(name: &str, on_image: bool) -> gtk::Label {
	//表示できる幅(半角換算)。✕ボタンと余白を引いたタイル内幅に合わせる
	const VISIBLE_WIDTH: usize = 8;
	let label = gtk::Label::new(Some(name));
	label.set_halign(gtk::Align::Start);
	label.set_single_line_mode(true);
	let _ = on_image;
	label.set_widget_name("pending-file-name");
	label.set_hexpand(true);
	label.set_xalign(0.0);
	//枠の中で縮める(自然幅ではみ出さないように)
	label.set_ellipsize(pango::EllipsizeMode::End);
	label.set_width_chars(1);

	let name_chars: Vec<char> = name.chars().collect();
	let total_width: usize = name_chars.iter().map(|ch| char_display_width(*ch)).sum();
	if total_width > VISIBLE_WIDTH {
		let mut text = String::new();
		let mut width = 0;
		for ch in &name_chars {
			let char_width = char_display_width(*ch);
			if width + char_width > VISIBLE_WIDTH {
				break;
			}
			text.push(*ch);
			width += char_width;
		}
		label.set_text(&text);
		//末尾まで流れたら先頭へ戻る。両端で少し止まる
		let label_weak = label.downgrade();
		let tick = Rc::new(Cell::new(0usize));
		glib::timeout_add_local(Duration::from_millis(220), move || {
			let label = match label_weak.upgrade() {
				Some(label) => label,
				None => return glib::ControlFlow::Break,
			};
			//開始位置の候補は各文字の先頭。表示幅に収まる最大の開始位置まで流す
			let mut start_list: Vec<usize> = Vec::new();
			let mut width_from_start = total_width;
			for (index, ch) in name_chars.iter().enumerate() {
				if width_from_start <= VISIBLE_WIDTH {
					start_list.push(index);
					break;
				}
				start_list.push(index);
				width_from_start -= char_display_width(*ch);
			}
			let cycle = start_list.len() + 6;
			let phase = tick.get() % cycle;
			tick.set(tick.get() + 1);
			let start = start_list[phase.saturating_sub(3).min(start_list.len() - 1)];
			let mut text = String::new();
			let mut width = 0;
			for ch in &name_chars[start..] {
				let char_width = char_display_width(*ch);
				if width + char_width > VISIBLE_WIDTH {
					break;
				}
				text.push(*ch);
				width += char_width;
			}
			label.set_text(&text);
			glib::ControlFlow::Continue
		});
	}
	label
}

//映像の先頭付近のフレームをffmpegで取り出す。無ければNone
fn video_frame_pixbuf(path: &std::path::Path) -> Option<gdk_pixbuf::Pixbuf> {
	//同じファイルで何度も取り出さないようキャッシュする
	thread_local! {
		static CACHE: std::cell::RefCell<
			std::collections::HashMap<(std::path::PathBuf, u64), Option<gdk_pixbuf::Pixbuf>>,
		> = std::cell::RefCell::new(std::collections::HashMap::new());
	}
	let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
	let key = (path.to_path_buf(), size);
	if let Some(cached) = CACHE.with(|cache| cache.borrow().get(&key).cloned()) {
		return cached;
	}
	let mut result = None;
	for seek in ["1", "0"] {
		let output_path = unique_temp_path(
			&std::env::temp_dir().join(format!("rumichat-thumb-{}.png", seek)),
		)
		.with_extension("png");
		let status = std::process::Command::new("ffmpeg")
			.args(["-v", "error", "-ss", seek, "-i"])
			.arg(path)
			.args([
				"-frames:v",
				"1",
				"-vf",
				"scale=256:-2",
				"-y",
			])
			.arg(&output_path)
			.stdout(std::process::Stdio::null())
			.stderr(std::process::Stdio::null())
			.status();
		if let Ok(status) = status {
			if status.success() {
				result = gdk_pixbuf::Pixbuf::from_file(&output_path).ok();
			}
		}
		let _ = std::fs::remove_file(&output_path);
		if result.is_some() {
			break;
		}
	}
	CACHE.with(|cache| {
		cache.borrow_mut().insert(key, result.clone());
	});
	result
}

//映像の先頭フレームをPNGバイト列で返す(スレッド間受け渡し用)。
//入力はローカルパスでもURLでもよい。URLのときはffmpegがRangeで
//必要な部分だけ読むので、動画全体をダウンロードせずに済む
fn video_frame_png_bytes(input: &str) -> Option<Vec<u8>> {
	for seek in ["1", "0"] {
		let output_path = unique_temp_path(
			&std::env::temp_dir().join(format!("rumichat-thumb-{}.png", seek)),
		)
		.with_extension("png");
		let mut child = match std::process::Command::new("ffmpeg")
			.args(["-v", "error", "-ss", seek, "-i", input])
			.args(["-frames:v", "1", "-vf", "scale=480:-2", "-y"])
			.arg(&output_path)
			.stdout(std::process::Stdio::null())
			.stderr(std::process::Stdio::null())
			.spawn()
		{
			Ok(child) => child,
			Err(_) => return None,
		};
		//ネットワーク入力で固まらないよう30秒で打ち切る
		let deadline = std::time::Instant::now() + Duration::from_secs(30);
		let status = loop {
			match child.try_wait() {
				Ok(Some(status)) => break Some(status),
				Ok(None) => {
					if std::time::Instant::now() >= deadline {
						let _ = child.kill();
						let _ = child.wait();
						break None;
					}
					std::thread::sleep(Duration::from_millis(50));
				}
				Err(_) => break None,
			}
		};
		let data = match status {
			Some(status) if status.success() => std::fs::read(&output_path).ok(),
			_ => None,
		};
		let _ = std::fs::remove_file(&output_path);
		if data.is_some() {
			return data;
		}
	}
	None
}

//タイルプレビュー用の画像。画像ファイルそのものか、映像の先頭フレーム
fn pending_preview_pixbuf(path: &std::path::Path, mimetype: &str) -> Option<gdk_pixbuf::Pixbuf> {
	if mimetype == "image/gif" {
		//GIFは全フレームを読まず、先頭フレームだけストリーミングで取る
		let mut player = GifStreamPlayer::new(path.to_path_buf(), Some((256, 256)));
		let mut frame = None;
		for _ in 0..200 {
			frame = player.tick();
			if frame.is_some() || player.eof {
				break;
			}
		}
		if frame.is_none() && player.eof {
			//静止GIF(1フレーム)は再生器から取れないので通常デコードへ
			frame = decode_image_file_scaled(path, 256, 256);
		}
		frame
	} else if mimetype.starts_with("image/") {
		//原本を一気にメモリへ読まず、少しずつ読んで縮小デコードする
		decode_image_file_scaled(path, 256, 256)
	} else if mimetype.starts_with("video/") {
		video_frame_pixbuf(path)
	} else {
		None
	}
}

//バイナリの先頭を大文字16進数で並べる(1行6バイト、最大5行)
fn hex_preview_text(path: &std::path::Path) -> Option<String> {
	use std::io::Read;
	let mut file = std::fs::File::open(path).ok()?;
	let mut buffer = [0u8; 30];
	let read = file.read(&mut buffer).ok()?;
	hex_preview_bytes(&buffer[..read])
}

fn hex_preview_bytes(data: &[u8]) -> Option<String> {
	if data.is_empty() {
		return None;
	}
	let mut line_list: Vec<String> = Vec::new();
	for chunk in data[..data.len().min(30)].chunks(6) {
		let parts: Vec<String> = chunk.iter().map(|byte| format!("{:02X}", byte)).collect();
		line_list.push(parts.join(" "));
	}
	Some(line_list.join("\n"))
}

//テキストファイルなら先頭数行を返す
fn text_preview_text(path: &std::path::Path) -> Option<String> {
	use std::io::Read;
	let mut file = std::fs::File::open(path).ok()?;
	let mut buffer = [0u8; 512];
	let read = file.read(&mut buffer).ok()?;
	text_preview_bytes(&buffer[..read])
}

fn text_preview_bytes(data: &[u8]) -> Option<String> {
	//末尾でUTF-8文字が切れていたら、そこまでで判定する
	let text = match std::str::from_utf8(data) {
		Ok(text) => text,
		Err(error) => std::str::from_utf8(&data[..error.valid_up_to()]).ok()?,
	};
	if text
		.chars()
		.any(|ch| ch.is_control() && ch != '\n' && ch != '\r' && ch != '\t')
	{
		return None;
	}
	let line_list: Vec<String> = text
		.lines()
		.take(5)
		.map(|line| line.chars().take(14).collect())
		.collect();
	if line_list.is_empty() {
		None
	} else {
		Some(line_list.join("\n"))
	}
}

//送信待ちファイル1件分の正方形タイル。
//上:ファイル名(長ければ自動スクロール) 中央:内容のプレビュー。
//画像は比率を変えず拡大してぼかしたものを背景に置き、
//その上にプレビューを中央で重ねる
fn build_pending_file_tile(app: &SharedApp, index: usize, path: &std::path::Path) -> gtk::Widget {
	let name = path
		.file_name()
		.map(|value| value.to_string_lossy().to_string())
		.unwrap_or_else(|| path.display().to_string());
	let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
	let mimetype = net::guess_mimetype(path);

	//プレビュー画像(画像そのもの/映像の先頭フレーム)
	let preview = pending_preview_pixbuf(path, &mimetype);
	//背景用のぼかし画像。比率は変えずタイルを覆う大きさにして、
	//一度小さくしてから拡大することでぼかす
	let background = preview.as_ref().and_then(|pixbuf| {
		let width = pixbuf.width();
		let height = pixbuf.height();
		if width <= 0 || height <= 0 {
			return None;
		}
		let ratio = f64::max(
			PENDING_TILE_SIZE as f64 / width as f64,
			PENDING_TILE_SIZE as f64 / height as f64,
		);
		let cover_width = (width as f64 * ratio).ceil() as i32;
		let cover_height = (height as f64 * ratio).ceil() as i32;
		pixbuf
			.scale_simple(cover_width, cover_height, gdk_pixbuf::InterpType::Bilinear)
			.and_then(|pixbuf| {
				pixbuf.scale_simple(
					(cover_width / 8).max(1),
					(cover_height / 8).max(1),
					gdk_pixbuf::InterpType::Bilinear,
				)
			})
			.and_then(|pixbuf| {
				pixbuf.scale_simple(
					cover_width,
					cover_height,
					gdk_pixbuf::InterpType::Bilinear,
				)
			})
			.map(|pixbuf| {
				pixbuf.new_subpixbuf(
					(cover_width - PENDING_TILE_SIZE) / 2,
					(cover_height - PENDING_TILE_SIZE) / 2,
					PENDING_TILE_SIZE,
					PENDING_TILE_SIZE,
				)
			})
	});
	let on_image = background.is_some();

	//タイル本体はオーバーレイ。背景・中央プレビュー・ファイル名を重ねる
	let tile = gtk::Overlay::new();
	tile.set_widget_name(if on_image {
		"pending-file-tile-image"
	} else {
		"pending-file-tile"
	});
	tile.set_size_request(PENDING_TILE_SIZE, PENDING_TILE_SIZE);
	//正方形を保つ(縦に伸びない)
	tile.set_hexpand(false);
	tile.set_vexpand(false);
	tile.set_valign(gtk::Align::Start);
	tile.set_overflow(gtk::Overflow::Hidden);
	tile.set_tooltip_text(Some(&format!("{} ({})", name, format_size(size))));

	match background {
		Some(pixbuf) => {
			let picture = gtk::Picture::for_pixbuf(&pixbuf);
			picture.set_content_fit(gtk::ContentFit::Cover);
			picture.set_size_request(PENDING_TILE_SIZE, PENDING_TILE_SIZE);
			tile.set_child(Some(&picture));
		}
		None => {
			let base = gtk::Box::new(gtk::Orientation::Vertical, 0);
			base.set_size_request(PENDING_TILE_SIZE, PENDING_TILE_SIZE);
			tile.set_child(Some(&base));
		}
	}

	//前景はグリッドで揃える(1列目:ファイル名、2列目:プレビュー)
	let foreground = gtk::Grid::new();
	foreground.set_hexpand(true);
	foreground.set_vexpand(true);
	foreground.set_row_spacing(2);
	foreground.set_margin_top(4);
	foreground.set_margin_bottom(4);
	foreground.set_margin_start(4);
	foreground.set_margin_end(4);

	//中央のプレビュー。画像/映像は縮小表示、テキストは先頭数行、
	//バイナリは先頭を大文字16進数で表示する
	let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
	content.set_halign(gtk::Align::Center);
	content.set_valign(gtk::Align::Center);
	if let Some(pixbuf) = &preview {
		let ratio = f64::min(
			(PENDING_TILE_SIZE - 12) as f64 / pixbuf.width() as f64,
			64.0 / pixbuf.height() as f64,
		);
		let scaled = pixbuf
			.scale_simple(
				((pixbuf.width() as f64 * ratio) as i32).max(1),
				((pixbuf.height() as f64 * ratio) as i32).max(1),
				gdk_pixbuf::InterpType::Bilinear,
			)
			.unwrap_or_else(|| pixbuf.clone());
		let image = gtk::Picture::for_pixbuf(&scaled);
		image.set_content_fit(gtk::ContentFit::Contain);
		image.set_can_shrink(true);
		image.set_size_request(PENDING_TILE_SIZE - 12, 64);
		image.set_halign(gtk::Align::Center);
		image.set_valign(gtk::Align::Center);
		//GIFは添付時プレビューでもストリーミング再生する
		if mimetype == "image/gif" {
			animate_picture(&image, path, PENDING_TILE_SIZE - 12, 64);
		}
		pack_start(&content, &image, true, true, 0);
	} else {
		let preview_text = text_preview_text(path).or_else(|| hex_preview_text(path));
		if let Some(text) = preview_text {
			let text_label = gtk::Label::new(Some(&text));
			text_label.set_widget_name("pending-file-preview-text");
			text_label.set_halign(gtk::Align::Center);
			text_label.set_xalign(0.0);
			pack_start(&content, &text_label, false, false, 0);
		}
		let extension = path
			.extension()
			.map(|value| value.to_string_lossy().to_uppercase())
			.unwrap_or_else(|| "FILE".to_string());
		let icon_label = gtk::Label::new(Some(&format!("📎 {} ({})", extension, format_size(size))));
		icon_label.set_widget_name("pending-file-name");
		icon_label.set_halign(gtk::Align::Center);
		pack_start(&content, &icon_label, false, false, 0);
	}
	content.set_hexpand(true);
	content.set_vexpand(true);
	foreground.attach(&content, 0, 1, 1, 1);

	//ファイル名の先頭に✕ボタン(このファイルだけ外す)。タイル上部に重ねる
	let name_row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
	name_row.set_widget_name(if on_image {
		"pending-file-name-row-on-image"
	} else {
		"pending-file-name-row"
	});
	//枠の横幅は親(タイル)の内幅いっぱいに揃える
	name_row.set_hexpand(true);
	name_row.set_halign(gtk::Align::Fill);
	name_row.set_valign(gtk::Align::Start);
	let remove_button = gtk::Button::with_label("✕");
	remove_button.set_has_frame(false);
	remove_button.set_tooltip_text(Some("この添付を外す"));
	let app_remove = app.clone();
	remove_button.connect_clicked(move |_| {
		{
			let mut borrowed = app_remove.borrow_mut();
			if index < borrowed.pending_file_list.len() {
				borrowed.pending_file_list.remove(index);
			}
		}
		refresh_pending_file_bar(&app_remove);
	});
	pack_start(&name_row, &remove_button, false, false, 0);
	pack_start(
		&name_row,
		&make_marquee_name_label(&name, on_image),
		false,
		false,
		0,
	);
	foreground.attach(&name_row, 0, 0, 1, 1);
	tile.add_overlay(&foreground);

	tile.upcast::<gtk::Widget>()
}

//送信待ちバーを横スクロールのタイル列として作り直す
fn refresh_pending_file_bar(app: &SharedApp) {
	let (path_list, pending_file_box, pending_file_bar) = {
		let borrowed = app.borrow();
		(
			borrowed.pending_file_list.clone(),
			borrowed.pending_file_box.clone(),
			borrowed.pending_file_bar.clone(),
		)
	};
	for child in children_of(&pending_file_box) {
		pending_file_box.remove(&child);
	}
	if path_list.is_empty() {
		pending_file_bar.set_visible(false);
		return;
	}
	for (index, path) in path_list.iter().enumerate() {
		let tile = build_pending_file_tile(app, index, path);
		pending_file_box.attach(&tile, index as i32, 0, 1, 1);
	}
	pending_file_bar.set_visible(true);
}

//添付ファイルを選んで送信待ちに入れる
//クリップボードに画像があれば添付待ちに追加する。処理したらtrue
fn paste_clipboard_image(app: &SharedApp) -> bool {
	use gdk::prelude::TextureExt;
	if app.borrow().current_room_id.is_none() || app.borrow().editing_active {
		return false;
	}
	let clipboard = app.borrow().entry.clipboard();
	let formats = clipboard.formats();
	let has_image = formats.contains_type(gdk::Texture::static_type())
		|| formats
			.mime_types()
			.iter()
			.any(|mime| mime.starts_with("image/"));
	if has_image == false {
		return false;
	}
	let app_clone = app.clone();
	clipboard.read_texture_async(None::<&gtk::gio::Cancellable>, move |result| {
		let texture = match result {
			Ok(Some(texture)) => texture,
			_ => return,
		};
		//PNGとして一時ファイルへ保存し、そのパスを添付待ちに入れる
		let dir = net::cache_dir().join("paste");
		if std::fs::create_dir_all(&dir).is_err() {
			return;
		}
		let millis = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.map(|duration| duration.as_millis())
			.unwrap_or(0);
		let path = dir.join(format!("paste-{}.png", millis));
		if texture.save_to_png(&path).is_err() {
			return;
		}
		{
			let mut borrowed = app_clone.borrow_mut();
			if borrowed.pending_file_list.len() < net::MAX_ATTACH_COUNT {
				borrowed.pending_file_list.push(path);
			}
		}
		refresh_pending_file_bar(&app_clone);
	});
	true
}

fn choose_attach_files(app: &SharedApp) {
	use gtk::gio::prelude::*;
	if app.borrow().current_room_id.is_none() || app.borrow().editing_active {
		return;
	}
	let window = app.borrow().window.clone();
	let dialog = gtk::FileChooserNative::new(
		Some("添付ファイルを選択"),
		Some(&window),
		gtk::FileChooserAction::Open,
		Some("開く"),
		Some("キャンセル"),
	);
	dialog.set_select_multiple(true);
	let modal_depth = app.borrow().modal_depth.clone();
	modal_depth.set(modal_depth.get() + 1);
	let app_clone = app.clone();
	dialog.connect_response(move |dialog, response| {
		let modal_depth = app_clone.borrow().modal_depth.clone();
		modal_depth.set(modal_depth.get() - 1);
		if response == gtk::ResponseType::Accept {
			let model = dialog.files();
			let mut borrowed = app_clone.borrow_mut();
			for i in 0..model.n_items() {
				if let Some(file) = model
					.item(i)
					.and_then(|object| object.downcast::<gtk::gio::File>().ok())
				{
					if let Some(path) = file.path() {
						if borrowed.pending_file_list.len() < net::MAX_ATTACH_COUNT {
							borrowed.pending_file_list.push(path);
						}
					}
				}
			}
		}
		refresh_pending_file_bar(&app_clone);
		dialog.destroy();
	});
	//ポップオーバーメニューが閉じるのと同時に開くと、メインウィンドウへ
	//フォーカスが移ってGdk-CRITICAL(surface thaw)が出ることがあるため、
	//1拍置いてから開く
	glib::idle_add_local_once(move || {
		dialog.show();
	});
}

//---------- メンション置換 ----------
//手元で分かっているUID→内部ID対応(プロフィール取得済み分)
fn known_uid_id_map(app: &App) -> HashMap<String, i64> {
	let mut map: HashMap<String, i64> = HashMap::new();
	for (user_id, profile) in app.profile_map.iter() {
		if let Some(uid) = &profile.uid {
			map.insert(uid.clone(), *user_id);
		}
	}
	map
}

//メンション対象としてよいユーザー内部ID一覧(部屋参加者+自分)。
//DMは相手+自分、グループ部屋は参加者一覧+自分。
//参加者一覧がまだ取れていない場合は空を返し、呼び出し側で制限なしとして扱う
fn mention_allowed_id_list(app: &App, room_id: i64) -> Vec<i64> {
	let mut id_list: Vec<i64> = Vec::new();
	for dm in &app.dm_list_data {
		if dm.room_id == room_id {
			id_list.push(dm.user_id);
			id_list.push(app.self_user_id);
			return id_list;
		}
	}
	for user in &app.group_user_list_data {
		id_list.push(user.user_id);
	}
	if id_list.is_empty() == false {
		id_list.push(app.self_user_id);
	}
	id_list
}

//送信時に@UIDを<@内部ID>へ置換する。対応は手元のプロフィール分を優先し、
//無い分はアカウント側のlookupで引く。存在しないUIDはそのまま残す。
//参加者一覧が分かっている場合は、その範囲のユーザーだけ置換する
fn convert_mention_for_send(
	config: &Config,
	text: &str,
	known_map: &HashMap<String, i64>,
	allowed_id_list: &[i64],
) -> String {
	let candidate_list = mention::candidate_uid_list(text);
	if candidate_list.is_empty() {
		return text.to_string();
	}
	let mut map: HashMap<String, i64> = HashMap::new();
	for uid in candidate_list {
		let mut user_id = known_map.get(&uid).copied();
		if user_id.is_none() {
			let lookup_path = format!("/api/lookup/user?uid={}", net::uri_escape(&uid));
			if let Ok(root) = net::unsigned_api(&config.account_url, "GET", &lookup_path, None) {
				user_id = root
					.get("ID")
					.and_then(|id_dict| value_i64(id_dict.get("ID")));
			}
		}
		if let Some(user_id) = user_id {
			if allowed_id_list.is_empty() || allowed_id_list.contains(&user_id) {
				map.insert(uid, user_id);
			}
		}
	}
	mention::replace_for_send(text, &map)
}

//---------- 送信・編集・削除 ----------
fn on_send(app: &SharedApp) {
	if app.borrow().editing_active {
		commit_editing(app);
		return;
	}
	let (room_id, text, file_list) = {
		let borrowed = app.borrow();
		let room_id = match borrowed.current_room_id {
			Some(id) => id,
			None => return,
		};
		(
			room_id,
			entry_text(&borrowed.entry),
			borrowed.pending_file_list.clone(),
		)
	};
	if text_is_blank(&text) && file_list.is_empty() {
		return;
	}
	set_entry_text(&app.borrow().entry, "");
	app.borrow_mut().pending_file_list.clear();
	refresh_pending_file_bar(app);
	let file_name_list: Vec<String> = file_list
		.iter()
		.map(|path| {
			path.file_name()
				.map(|name| name.to_string_lossy().to_string())
				.unwrap_or_else(|| path.display().to_string())
		})
		.collect();
	let token = add_dummy_message(app, room_id, &text, &file_name_list);
	let progress_sender = app.borrow().job_sender.clone();
	let known_map = known_uid_id_map(&app.borrow());
	let allowed_id_list = mention_allowed_id_list(&app.borrow(), room_id);
	spawn_job(app, move |config, auth| {
		//送信時に@UIDを<@内部ID>へ、:名前:を:ID:へ置換する(無いものはそのまま)
		let text = convert_mention_for_send(config, &text, &known_map, &allowed_id_list);
		let text = emoji::convert_for_send(&text);
		let result = if file_list.is_empty() {
			chat_api(
				config,
				auth,
				"POST",
				&format!("/api/room/{}/message", room_id),
				Some(net::dict_of(vec![("TEXT", Value::String(text))])),
			)
		} else {
			//先に分割アップロードしてから、アップロードID付きで送信する
			let progress = |sent: u64, total: u64| {
				let _ = progress_sender.send(Job::UploadProgress(token, sent, total));
			};
			match net::upload_file_list(auth, &config.chat_url, &file_list, &progress) {
				Ok(upload_id) => chat_api(
					config,
					auth,
					"POST",
					&format!("/api/room/{}/message", room_id),
					Some(net::dict_of(vec![
						("TEXT", Value::String(text)),
						("UPLOAD_ID", Value::I64(upload_id)),
					])),
				),
				Err(detail) => Err(detail),
			}
		};
		Job::Send(token, file_list, result)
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
		let self_user_id = borrowed.self_user_id;
		if let Some(row) = borrowed
			.rows
			.iter_mut()
			.find(|r| r.dummy_token == 0 && r.message_id == message_id)
		{
			row.edit_pending = true;
			row.text = edited_text.clone();
			let _ = render_message_body(&row.body, &row.body_link_list, &edited_text);
			refresh_mention_highlight(row, self_user_id);
			row.row.set_opacity(0.45);
		}
		let row_index = borrowed
			.rows
			.iter()
			.position(|r| r.dummy_token == 0 && r.message_id == message_id);
		if let Some(index) = row_index {
			let head = format!("{}  #{}  編集送信中…", borrowed.display_name(borrowed.self_user_id), message_id);
			set_selectable_label_text(&borrowed.rows[index].head, &head);
		}
	}
	let known_map = known_uid_id_map(&app.borrow());
	let allowed_id_list = mention_allowed_id_list(&app.borrow(), room_id);
	spawn_job(app, move |config, auth| {
		let send_text = convert_mention_for_send(config, &edited_text, &known_map, &allowed_id_list);
		let send_text = emoji::convert_for_send(&send_text);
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
				Some(net::dict_of(vec![("TEXT", Value::String(send_text))])),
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
	//<@内部ID>は@UID表示で編集欄へ入れる(送信時に置換し直す)
	let entry_text_value = mention::display_text(&row.text);
	set_entry_text(&app.entry, &entry_text_value);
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

fn on_entry_key_press(
	app: &SharedApp,
	key: gdk::Key,
	state: gdk::ModifierType,
) -> glib::Propagation {
	//IME変換中は確定・候補選択のキーをIMへそのまま渡す
	if app.borrow().entry_preedit_active.get() {
		return glib::Propagation::Proceed;
	}
	match key {
		//送信・改行の割り当ては設定に従う(既定はEnterで送信、Shift+Enterで改行。
		//複数行入力・ペーストはそのまま送る)
		gdk::Key::Return | gdk::Key::KP_Enter => {
			let settings = app.borrow().settings;
			//macOSではCtrlの代わりに⌘キーで判定する
			#[cfg(target_os = "macos")]
			let primary = state.contains(gdk::ModifierType::META_MASK);
			#[cfg(not(target_os = "macos"))]
			let primary = state.contains(gdk::ModifierType::CONTROL_MASK);
			let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
			match entry_key_action(settings, shift, primary) {
				EntryKeyAction::Send => {
					on_send(app);
					glib::Propagation::Stop
				}
				EntryKeyAction::Newline => {
					if primary {
						//Ctrl+Enter(macOSでは⌘+↵)はTextViewの既定では
						//改行にならないため、自分で入れる
						app.borrow().entry.buffer().insert_at_cursor("\n");
						glib::Propagation::Stop
					} else {
						//Enter・Shift+Enterの改行はTextViewの既定処理に任せる
						glib::Propagation::Proceed
					}
				}
				EntryKeyAction::Proceed => glib::Propagation::Proceed,
			}
		}
		gdk::Key::Up => {
			let mut borrowed = app.borrow_mut();
			if borrowed.editing_active == false {
				if entry_text(&borrowed.entry).is_empty() == false {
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
			if entry_text(&borrowed.entry) != borrowed.editing_original_text {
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
		gdk::Key::Down => {
			let mut borrowed = app.borrow_mut();
			if borrowed.editing_active == false {
				return glib::Propagation::Proceed;
			}
			if entry_text(&borrowed.entry) != borrowed.editing_original_text {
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
						set_entry_text(&borrowed.entry, &draft);
					}
				}
			}
			glib::Propagation::Stop
		}
		gdk::Key::Escape => {
			let mut borrowed = app.borrow_mut();
			if borrowed.editing_active {
				let draft = borrowed.editing_saved_draft.clone();
				cancel_editing(&mut borrowed);
				set_entry_text(&borrowed.entry, &draft);
				return glib::Propagation::Stop;
			}
			glib::Propagation::Proceed
		}
		gdk::Key::v | gdk::Key::V => {
			//Ctrl+V(macOSでは⌘V)。クリップボードに画像があれば
			//テキスト貼り付けではなく添付として扱う
			#[cfg(target_os = "macos")]
			let primary = state.contains(gdk::ModifierType::META_MASK);
			#[cfg(not(target_os = "macos"))]
			let primary = state.contains(gdk::ModifierType::CONTROL_MASK);
			if primary && paste_clipboard_image(app) {
				glib::Propagation::Stop
			} else {
				glib::Propagation::Proceed
			}
		}
		_ => glib::Propagation::Proceed,
	}
}

fn start_editing_message(app: &SharedApp, message_id: i64) {
	let mut borrowed = app.borrow_mut();
	if borrowed.editing_active {
		return;
	}
	borrowed.editing_saved_draft = entry_text(&borrowed.entry);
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
			entry_text(&borrowed.entry),
			borrowed.editing_original_text.clone(),
			borrowed.editing_dummy_token,
			borrowed.editing_message_id,
			borrowed.current_room_id.unwrap_or(0),
		)
	};
	if text_is_blank(&edited_text) {
		return;
	}
	if edited_text == original_text || edited_text == mention::display_text(&original_text) {
		let mut borrowed = app.borrow_mut();
		let draft = borrowed.editing_saved_draft.clone();
		cancel_editing(&mut borrowed);
		set_entry_text(&borrowed.entry, &draft);
		return;
	}
	{
		let mut borrowed = app.borrow_mut();
		cancel_editing(&mut borrowed);
		set_entry_text(&borrowed.entry, "");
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
				let self_user_id = borrowed.self_user_id;
				if let Some(row) = borrowed
					.rows
					.iter_mut()
					.find(|r| r.dummy_token == dummy_token)
				{
					row.text = edited_text.clone();
					let _ = render_message_body(&row.body, &row.body_link_list, &edited_text);
					refresh_mention_highlight(row, self_user_id);
					let head = "送信中・編集保留…".to_string();
					set_selectable_label_text(&row.head, &head);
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
				if app.borrow().stick_to_bottom.get() {
					//一番下を見ている間は届いた分も既読にする
					if let Some(room_id) = room_id {
						post_room_ack(app, room_id);
					}
				} else if let Some(room_id) = room_id {
					//遡って読んでいる間の新着は未読として緑丸を付ける。
					//一番下へ戻った時点で既読更新する
					let mut borrowed = app.borrow_mut();
					*borrowed.unread.entry(room_id).or_insert(0) += 1;
					borrowed.rebuild_left_list();
				}
			} else if let Some(room_id) = room_id {
				{
					let mut borrowed = app.borrow_mut();
					*borrowed.unread.entry(room_id).or_insert(0) += 1;
					if let Some(group_id) =
						borrowed.room_group_map.get(&room_id).copied()
					{
						borrowed
							.group_unread_room_map
							.entry(group_id)
							.or_insert_with(HashSet::new)
							.insert(room_id);
					}
					borrowed.rebuild_left_list();
				}
				app.borrow().rebuild_group_bar(app);
			}
		}
		"UPDATE_MESSAGE" => {
			if is_current_room == false {
				return;
			}
			match new_text {
				Some(new_text) => {
					//編集でメンション一覧も変わり得る。通知に無ければ単体取得で取り直す
					let mention_id_list = frame
						.get("MESSAGE")
						.and_then(|message| parse_mention_id_list(message));
					app.borrow()
						.db
						.cache_message_update_text(message_id, &new_text);
					if let Some(list) = &mention_id_list {
						app.borrow()
							.db
							.cache_message_update_mention_list(message_id, list);
					}
					let mut borrowed = app.borrow_mut();
					let self_user_id = borrowed.self_user_id;
					let mut found = false;
					for row in borrowed.rows.iter_mut() {
						if row.dummy_token == 0 && row.message_id == message_id {
							row.text = new_text.clone();
							if let Some(list) = &mention_id_list {
								row.mention_id_list = list.clone();
							}
							let _ = render_message_body(&row.body, &row.body_link_list, &new_text);
							refresh_mention_highlight(row, self_user_id);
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
					drop(borrowed);
					if found && mention_id_list.is_none() {
						fetch_message_detail(app, message_id);
					}
				}
				None => fetch_message_detail(app, message_id),
			}
		}
		"DELETE_MESSAGE" => {
			app.borrow().db.cache_message_delete(message_id);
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
		for child in children_of(&self.left_list) {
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
				let icon = make_icon_image(&self.icon_pixbuf(dm.user_id, 32));
				let label = gtk::Label::new(Some(&label_text));
				label.set_ellipsize(pango::EllipsizeMode::End);
				label.set_halign(gtk::Align::Start);
				pack_start(&hbox, &make_unread_dot(unread > 0), false, false, 0);
				pack_start(&hbox, &icon, false, false, 0);
				pack_start(&hbox, &label, true, true, 0);
				hbox.set_margin_start(8);
				hbox.set_margin_end(8);
				hbox.set_margin_top(4);
				hbox.set_margin_bottom(4);
				row.set_child(Some(&hbox));
				unsafe {
					row.set_data("room-id", dm.room_id);
					row.set_data("title", self.display_name(dm.user_id));
				}
				if self.current_room_id == Some(dm.room_id) {
					selected_row = Some(row.clone());
				}
				self.left_list.append(&row);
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
				let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 6);
				let label = gtk::Label::new(Some(&label_text));
				label.set_ellipsize(pango::EllipsizeMode::End);
				label.set_halign(gtk::Align::Start);
				hbox.set_margin_start(8);
				hbox.set_margin_end(8);
				hbox.set_margin_top(4);
				hbox.set_margin_bottom(4);
				//未読数0でもメンション未読が有れば緑丸を出す
				let is_unread = unread > 0
					|| self
						.group_unread_room_map
						.get(&self.current_group_id)
						.map(|set| set.contains(&room.id))
						.unwrap_or(false);
				pack_start(&hbox, &make_unread_dot(is_unread), false, false, 0);
				pack_start(&hbox, &label, true, true, 0);
				row.set_child(Some(&hbox));
				unsafe {
					row.set_data("room-id", room.id);
					row.set_data("title", room.name.clone());
				}
				if self.current_room_id == Some(room.id) {
					selected_row = Some(row.clone());
				}
				self.left_list.append(&row);
			}
		}
		//再構築で消えた選択状態を戻す。left_rebuildingが立っている間は
		//row-selectedハンドラが弾くので、部屋を開き直すことはない
		if let Some(row) = selected_row.as_ref() {
			self.left_list.select_row(Some(row));
		}
		self.left_rebuilding.set(false);
	}

	fn rebuild_member_icons(&self) {
		for child in children_of(&self.member_icon_box) {
			self.member_icon_box.remove(&child);
		}
		//グループ部屋を開いているときだけ、部屋名の横にメンバーアイコンを並べる。
		//DMとグループ未選択（部屋未選択）では出さない
		if self.current_is_home || self.current_room_id.is_none() {
			self.member_icon_scroll.set_visible(false);
			return;
		}
		if self.group_user_list_data.is_empty() {
			if self.group_user_loading {
				let label = gtk::Label::new(Some("メンバー読み込み中…"));
				label.set_valign(gtk::Align::Center);
				pack_start(&self.member_icon_box, &label, false, false, 0);
			}
		} else {
			//参加順のまま並べる。オフラインはアイコンを薄くし、
			//右下の状態ドットとツールチップでも分かるようにする
			for user in &self.group_user_list_data {
				let overlay = gtk::Overlay::new();
				let icon = make_icon_image(&self.icon_pixbuf(user.user_id, 28));
				if user.is_online == false {
					icon.set_opacity(0.35);
				}
				overlay.set_child(Some(&icon));
				let status_dot = gtk::Label::new(None);
				status_dot.set_markup(if user.is_online {
					"<span foreground=\"#2EAD33\" size=\"8000\">●</span>"
				} else {
					"<span foreground=\"#999999\" size=\"8000\">●</span>"
				});
				status_dot.set_halign(gtk::Align::End);
				status_dot.set_valign(gtk::Align::End);
				overlay.add_overlay(&status_dot);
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
				pack_start(&self.member_icon_box, &overlay, false, false, 0);
			}
		}
		self.member_icon_scroll.set_visible(true);
	}

	fn rebuild_group_bar(&self, app: &SharedApp) {
		for child in children_of(&self.group_bar) {
			self.group_bar.remove(&child);
		}
		let home_button = gtk::Button::with_label("⌂");
		home_button.set_widget_name(if self.current_is_home {
			"group-icon-selected"
		} else {
			"group-icon"
		});
		home_button.set_size_request(48, 48);
		home_button.set_valign(gtk::Align::Center);
		home_button.set_tooltip_text(Some("ホーム"));
		let app_home = app.clone();
		home_button.connect_clicked(move |_| {
			//クリック処理中にボタン自身を破棄するとGTK内部が解放済みウィジェットを触る
			let app_home = app_home.clone();
			glib::idle_add_local_once(move || select_home(&app_home));
		});
		pack_start(&self.group_bar, &home_button, false, false, 0);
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
			button.set_valign(gtk::Align::Center);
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
			//未読のグループはアイコン右下に緑丸を付ける
			let overlay = gtk::Overlay::new();
			overlay.set_child(Some(&button));
			let is_unread = self
				.group_unread_room_map
				.get(&group.id)
				.map(|set| set.is_empty() == false)
				.unwrap_or(false);
			if is_unread {
				let dot = make_unread_dot(true);
				dot.set_halign(gtk::Align::End);
				dot.set_valign(gtk::Align::End);
				dot.set_margin_end(2);
				dot.set_margin_bottom(2);
				overlay.add_overlay(&dot);
			}
			pack_start(&self.group_bar, &overlay, false, false, 0);
		}
		let plus_button = gtk::Button::with_label("+");
		plus_button.set_widget_name("group-icon");
		plus_button.set_size_request(48, 48);
		plus_button.set_valign(gtk::Align::Center);
		let app_plus = app.clone();
		plus_button.connect_clicked(move |button| {
			show_create_menu(&app_plus, button);
		});
		pack_start(&self.group_bar, &plus_button, false, false, 0);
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

//入力欄の+ボタンのメニュー。グループバーの+(グループ作成等)とは別に作る
//絵文字ピッカー。カテゴリ名→水平線→絵文字の並びをスクロール一覧に
//繰り返し、絵文字をクリックすると入力欄のカーソル位置へ:名前:を入れる。
//数千件あるので、1行(見出し or 絵文字11個)を1項目とする
//ListViewでウィジェットを使い回す仮想化方式にする
thread_local! {
	//ピッカーは一度作ったら使い回す。開くたびに作り直すと
	//サーフェス初期化や一覧構築で遅くなるため
	static EMOJI_PICKER_POPOVER: RefCell<Option<gtk::Popover>> =
		RefCell::new(None);
}

fn show_emoji_picker(app: &SharedApp, button: &gtk::Button) {
	let popover = build_emoji_picker(app, button);
	if popover.parent().as_ref() != Some(button.upcast_ref::<gtk::Widget>()) {
		popover.unparent();
		popover.set_parent(button);
	}
	popover.popup();
}

fn build_emoji_picker(app: &SharedApp, button: &gtk::Button) -> gtk::Popover {
	if let Some(popover) =
		EMOJI_PICKER_POPOVER.with(|stored| stored.borrow().clone())
	{
		return popover;
	}
	use std::sync::mpsc::channel;
	const CELL: i32 = 34;
	const WIDTH: i32 = 380;
	const COLS: usize = (WIDTH / CELL) as usize;
	#[derive(Clone)]
	enum RowKind {
		Header(String),
		Items(Vec<(usize, usize)>),
	}
	#[derive(Default)]
	struct PickerState {
		section_list: Vec<(String, Vec<(String, emoji::EmojiInfo)>)>,
		//アニメーション中の絵文字(画像, ID, 名前)。名前が変わったら外す
		animated_list: Vec<(glib::WeakRef<gtk::Picture>, i64, String)>,
		//ロード中の絵文字(画像, ID, 名前)。届いたら直接差し替える
		pending_list: Vec<(glib::WeakRef<gtk::Picture>, i64, String)>,
		loading: bool,
		render_generation: u64,
	}
	let state = Rc::new(RefCell::new(PickerState::default()));
	let popover = gtk::Popover::new();
	popover.set_parent(button);
	let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
	//中身で横幅が変わらないよう固定する
	vbox.set_size_request(WIDTH + 16, -1);
	vbox.set_margin_start(8);
	vbox.set_margin_end(8);
	vbox.set_margin_top(8);
	vbox.set_margin_bottom(8);
	let search = gtk::Entry::new();
	search.set_placeholder_text(Some("絵文字名で検索"));
	let model = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
	let selection = gtk::NoSelection::new(Some(model.clone()));
	let factory = gtk::SignalListItemFactory::new();
	{
		let app = app.clone();
		let popover = popover.clone();
		factory.connect_setup(move |_, list_item| {
			let list_item = list_item
				.downcast_ref::<gtk::ListItem>()
				.expect("ListItem");
			//見出し・水平線・絵文字行を1つの箱に入れ、bindで出し分ける
			let row_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
			let header = gtk::Label::new(None);
			header.set_halign(gtk::Align::Start);
			header.set_ellipsize(pango::EllipsizeMode::End);
			header.set_max_width_chars(40);
			header.set_margin_top(6);
			let attr_list = pango::AttrList::new();
			attr_list.insert(pango::AttrInt::new_weight(pango::Weight::Bold));
			header.set_attributes(Some(&attr_list));
			let separator =
				gtk::Separator::new(gtk::Orientation::Horizontal);
			let items_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
			for _ in 0..COLS {
				let picture = gtk::Picture::new();
				picture.set_size_request(CELL, CELL);
				picture.set_content_fit(gtk::ContentFit::ScaleDown);
				picture.set_can_shrink(true);
				let app = app.clone();
				let popover = popover.clone();
				let picture_weak = picture.downgrade();
				let click = gtk::GestureClick::new();
				click.connect_pressed(move |_, _, _, _| {
					if let Some(picture) = picture_weak.upgrade() {
						let name = picture.widget_name().to_string();
						if name.is_empty() == false {
							let entry = app.borrow().entry.clone();
							entry
								.buffer()
								.insert_at_cursor(&format!(":{}:", name));
							popover.popdown();
							entry.grab_focus();
						}
					}
				});
				picture.add_controller(click);
				pack_start(&items_box, &picture, false, false, 0);
			}
			pack_start(&row_box, &header, false, false, 0);
			pack_start(&row_box, &separator, false, false, 0);
			pack_start(&row_box, &items_box, false, false, 0);
			list_item.set_child(Some(&row_box));
			list_item.set_activatable(false);
			list_item.set_selectable(false);
		});
	}
	{
		let state = state.clone();
		let app = app.clone();
		factory.connect_bind(move |_, list_item| {
			let list_item = list_item
				.downcast_ref::<gtk::ListItem>()
				.expect("ListItem");
			let row = list_item
				.item()
				.and_downcast::<glib::BoxedAnyObject>()
				.expect("BoxedAnyObject");
			let row = row.borrow::<RowKind>();
			let row_box = list_item
				.child()
				.and_downcast::<gtk::Box>()
				.expect("row Box");
			let header = row_box
				.first_child()
				.and_downcast::<gtk::Label>()
				.expect("header");
			let separator = header
				.next_sibling()
				.and_downcast::<gtk::Separator>()
				.expect("separator");
			let items_box = separator
				.next_sibling()
				.and_downcast::<gtk::Box>()
				.expect("items Box");
			let mut animated_push_list = Vec::new();
			let mut pending_push_list = Vec::new();
			match &*row {
				RowKind::Header(name) => {
					header.set_text(name);
					header.set_visible(true);
					separator.set_visible(true);
					items_box.set_visible(false);
				}
				RowKind::Items(item_list) => {
					header.set_visible(false);
					separator.set_visible(false);
					items_box.set_visible(true);
					let item_list: Vec<emoji::EmojiInfo> = {
						let borrowed = state.borrow();
						item_list
							.iter()
							.filter_map(|(section, index)| {
								borrowed
									.section_list
									.get(*section)
									.and_then(|(_, list)| list.get(*index))
									.map(|(_, item)| item.clone())
							})
							.collect()
					};
					let mut picture = items_box.first_child();
					for col in 0..COLS {
						let widget = match picture.clone() {
							Some(widget) => widget,
							None => break,
						};
						picture = widget.next_sibling();
						let picture = widget
							.downcast::<gtk::Picture>()
							.expect("Picture");
						match item_list.get(col) {
							Some(item) => {
								picture.set_visible(true);
								if picture.widget_name().as_str() != item.name
								{
									picture.set_widget_name(&item.name);
									picture
										.set_tooltip_text(Some(&item.name));
								}
								let texture = match emoji_animation(item.id) {
									Some(animation) => {
										animated_push_list.push((
											picture.downgrade(),
											item.id,
											item.name.clone(),
										));
										Some(animation.texture().clone())
									}
									None => {
										if (item.mimetype == "image/gif"
											|| item.mimetype == "image/apng")
											&& EMOJI_ANIMATION_CACHE.with(
												|cache| {
													cache
														.borrow()
														.contains_key(&item.id)
												},
											) == false
										{
											emoji_animation_request(
												&app, item.id,
											);
										}
										emoji_texture(item.id)
									}
								};
								if texture.is_none() {
									pending_push_list.push((
										picture.downgrade(),
										item.id,
										item.name.clone(),
									));
								}
								match texture {
									Some(texture) => {
										picture.set_paintable(Some(&texture));
									}
									None => {
										picture.set_paintable(Some(
											&emoji_placeholder_texture(),
										));
										ensure_emoji_image(&app, item.id);
									}
								}
							}
							None => {
								picture.set_visible(false);
								picture.set_widget_name("");
								picture.set_paintable(None::<&gdk::Texture>);
							}
						}
					}
				}
			}
			if animated_push_list.is_empty() == false
				|| pending_push_list.is_empty() == false
			{
				let mut borrowed = state.borrow_mut();
				borrowed.animated_list.extend(animated_push_list);
				borrowed.pending_list.extend(pending_push_list);
			}
		});
	}
	let list_view = gtk::ListView::new(Some(selection), Some(factory));
	list_view.set_size_request(WIDTH, -1);
	list_view.set_single_click_activate(false);
	let scroll = gtk::ScrolledWindow::new();
	scroll.set_min_content_width(WIDTH);
	scroll.set_max_content_width(WIDTH);
	scroll.set_propagate_natural_width(false);
	scroll.set_min_content_height(300);
	scroll.set_max_content_height(300);
	scroll.set_propagate_natural_height(false);
	//スクロールバーは重ねず常時表示のGtk既定の挙動にする
	scroll.set_overlay_scrolling(false);
	scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Always);
	scroll.set_child(Some(&list_view));
	//ホイールは大きく・滑らかに。目標位置へ毎フレーム寄せる
	{
		let adjustment = scroll.vadjustment();
		let target = Rc::new(Cell::new(adjustment.value()));
		let ticking = Rc::new(Cell::new(false));
		let wheel = gtk::EventControllerScroll::new(
			gtk::EventControllerScrollFlags::VERTICAL,
		);
		let list_view_weak = list_view.downgrade();
		//精密スクロールの慣性用。直近の速度(px/イベント)を覚える
		let velocity = Rc::new(Cell::new(0.0f64));
		let velocity_scroll = velocity.clone();
		let adjustment_scroll = adjustment.clone();
		let target_scroll = target.clone();
		let ticking_scroll = ticking.clone();
		wheel.connect_scroll(move |controller, _dx, dy| {
			let adjustment = &adjustment_scroll;
			let target = &target_scroll;
			let ticking = &ticking_scroll;
			if dy == 0.0 {
				return glib::Propagation::Proceed;
			}
			//トラックパッド等の精密スクロールはdyがピクセル単位で
			//来るので、そのまま比例させて即座に動かす。
			//ホイールの刻みだけ大きく・滑らかにする
			if controller.unit() == gdk::ScrollUnit::Surface {
				let max =
					(adjustment.upper() - adjustment.page_size()).max(0.0);
				target.set((adjustment.value() + dy).clamp(0.0, max));
				adjustment.set_value(target.get());
				velocity_scroll
					.set(velocity_scroll.get() * 0.5 + dy * 0.5);
				return glib::Propagation::Stop;
			}
			let max = (adjustment.upper() - adjustment.page_size()).max(0.0);
			//止まっているときは現在位置から、動いているときは目標から足す
			let base = if ticking.get() {
				target.get()
			} else {
				adjustment.value()
			};
			target.set((base + dy * 180.0).clamp(0.0, max));
			if ticking.get() == false {
				ticking.set(true);
				let adjustment = adjustment.clone();
				let target = target.clone();
				let ticking = ticking.clone();
				if let Some(list_view) = list_view_weak.upgrade() {
					list_view.add_tick_callback(move |_, _| {
						let current = adjustment.value();
						let diff = target.get() - current;
						if diff.abs() < 0.5 {
							adjustment.set_value(target.get());
							ticking.set(false);
							return glib::ControlFlow::Break;
						}
						adjustment.set_value(current + diff * 0.35);
						glib::ControlFlow::Continue
					});
				} else {
					ticking.set(false);
				}
			}
			glib::Propagation::Stop
		});
		//指を離したら慣性で滑らせる
		{
			let adjustment = adjustment.clone();
			let target = target.clone();
			let list_view_weak = list_view.downgrade();
			wheel.connect_scroll_end(move |_| {
				if velocity.get().abs() < 1.0 {
					return;
				}
				let Some(list_view) = list_view_weak.upgrade() else {
					return;
				};
				let adjustment = adjustment.clone();
				let target = target.clone();
				let velocity = velocity.clone();
				list_view.add_tick_callback(move |_, _| {
					let max = (adjustment.upper()
						- adjustment.page_size())
					.max(0.0);
					let next = (adjustment.value() + velocity.get())
						.clamp(0.0, max);
					adjustment.set_value(next);
					target.set(next);
					velocity.set(velocity.get() * 0.94);
					if velocity.get().abs() < 0.5
						|| next <= 0.0
						|| next >= max
					{
						velocity.set(0.0);
						glib::ControlFlow::Break
					} else {
						glib::ControlFlow::Continue
					}
				});
			});
		}
		list_view.add_controller(wheel);
	}
	let status = gtk::Label::new(Some("読み込み中…"));
	status.set_halign(gtk::Align::Start);
	pack_start(&vbox, &search, false, false, 0);
	pack_start(&vbox, &scroll, true, true, 0);
	pack_start(&vbox, &status, false, false, 0);
	popover.set_child(Some(&vbox));

	//検索語で絞って行モデルを作り直す
	let render_items: Rc<dyn Fn()> = {
		let state = state.clone();
		let search = search.clone();
		let status = status.clone();
		let model = model.clone();
		Rc::new(move || {
			let query = search.text().to_string().to_lowercase();
			let mut total = 0usize;
			let mut row_list: Vec<glib::BoxedAnyObject> = Vec::new();
			{
				let borrowed = state.borrow();
				for (section, (category_name, item_list)) in
					borrowed.section_list.iter().enumerate()
				{
					let shown_list: Vec<(usize, usize)> = item_list
						.iter()
						.enumerate()
						.filter(|(_, (lower_name, _))| {
							query.is_empty() || lower_name.contains(&query)
						})
						.map(|(index, _)| (section, index))
						.collect();
					if shown_list.is_empty() {
						continue;
					}
					total += shown_list.len();
					row_list.push(glib::BoxedAnyObject::new(
						RowKind::Header(category_name.clone()),
					));
					for chunk in shown_list.chunks(COLS) {
						row_list.push(glib::BoxedAnyObject::new(
							RowKind::Items(chunk.to_vec()),
						));
					}
				}
			}
			//行モデルを一度に入れ替えるとGUIが固まるので、
			//少しずつ入れる
			let generation = {
				let mut borrowed = state.borrow_mut();
				borrowed.render_generation += 1;
				borrowed.render_generation
			};
			let first_count = row_list.len().min(60);
			model.splice(0, model.n_items(), &row_list[..first_count]);
			if row_list.len() > first_count {
				let model = model.clone();
				let state = state.clone();
				let mut rest: std::collections::VecDeque<
					glib::BoxedAnyObject,
				> = row_list.into_iter().skip(first_count).collect();
				glib::idle_add_local(move || {
					if state.borrow().render_generation != generation {
						return glib::ControlFlow::Break;
					}
					let chunk: Vec<glib::BoxedAnyObject> =
						rest.drain(..rest.len().min(60)).collect();
					model.splice(model.n_items(), 0, &chunk);
					if rest.is_empty() {
						glib::ControlFlow::Break
					} else {
						glib::ControlFlow::Continue
					}
				});
			}
			if state.borrow().loading {
				status.set_text("読み込み中…");
			} else {
				status.set_text(&format!("{}件", total));
			}
		})
	};
	{
		let render_items = render_items.clone();
		let generation = Rc::new(Cell::new(0u64));
		search.connect_changed(move |_| {
			//入力のたびに全件絞り込むと重いので、少し待ってから
			generation.set(generation.get() + 1);
			let current = generation.get();
			let generation = generation.clone();
			let render_items = render_items.clone();
			glib::timeout_add_local_once(
				std::time::Duration::from_millis(120),
				move || {
					if generation.get() == current {
						render_items();
					}
				},
			);
		});
	}

	//カテゴリと絵文字の一覧取得(起動時に取得済みならそれを使う)
	if emoji::registry_loaded() {
		state.borrow_mut().section_list = emoji::registry_category_list()
			.into_iter()
			.map(|(id, name)| {
				(
					name,
					emoji::registry_category_items(id)
						.into_iter()
						.map(|item| (item.name.to_lowercase(), item))
						.collect(),
				)
			})
			.collect();
		render_items();
	} else {
		state.borrow_mut().loading = true;
		render_items();
		let (sender, receiver) =
			channel::<Vec<(String, Vec<(String, emoji::EmojiInfo)>)>>();
		std::thread::spawn(move || {
			let section_list = emoji::category_list()
				.into_iter()
				.map(|(id, name)| {
					(
						name,
						emoji::category_items(id)
							.into_iter()
							.map(|item| (item.name.to_lowercase(), item))
							.collect(),
					)
				})
				.collect();
			let _ = sender.send(section_list);
		});
		let state = state.clone();
		let render_items = render_items.clone();
		let status = status.clone();
		glib::timeout_add_local(Duration::from_millis(50), move || {
			match receiver.try_recv() {
				Ok(section_list) => {
					if section_list.is_empty() {
						state.borrow_mut().loading = false;
						status.set_text("絵文字サーバーへ接続できませんでした");
						return glib::ControlFlow::Break;
					}
					{
						let mut borrowed = state.borrow_mut();
						borrowed.section_list = section_list;
						borrowed.loading = false;
					}
					render_items();
					glib::ControlFlow::Break
				}
				Err(std::sync::mpsc::TryRecvError::Empty) => {
					glib::ControlFlow::Continue
				}
				Err(_) => glib::ControlFlow::Break,
			}
		});
	}

	//画像が届いたら該当Pictureだけ直接差し替える。
	//モデル全体をitems_changedするとスクロール位置が暴れるため
	{
		let state = state.clone();
		let popover_weak = popover.downgrade();
		glib::timeout_add_local(Duration::from_millis(100), move || {
			let Some(popover) = popover_weak.upgrade() else {
				return glib::ControlFlow::Break;
			};
			if popover.is_visible() {
				let pending_list =
					std::mem::take(&mut state.borrow_mut().pending_list);
				let mut rest_list = Vec::new();
				let mut seen = HashSet::new();
				for (weak, id, name) in pending_list {
					let Some(picture) = weak.upgrade() else {
						continue;
					};
					if picture.widget_name().as_str() != name
						|| seen.insert((picture.as_ptr() as usize, id))
							== false
					{
						continue;
					}
					if let Some(animation) = emoji_animation(id) {
						picture.set_paintable(Some(animation.texture()));
						state.borrow_mut().animated_list.push((
							weak, id, name,
						));
					} else if let Some(texture) = emoji_texture(id) {
						picture.set_paintable(Some(&texture));
					} else if emoji_image_cached(id).is_some() {
						//取得失敗は灰色四角のまま確定
					} else {
						rest_list.push((weak, id, name));
					}
				}
				state.borrow_mut().pending_list.extend(rest_list);
			}
			glib::ControlFlow::Continue
		});
	}

	//GIF/APNG絵文字のフレーム送り
	{
		let state = state.clone();
		let popover_weak = popover.downgrade();
		glib::timeout_add_local(Duration::from_millis(50), move || {
			let Some(popover) = popover_weak.upgrade() else {
				return glib::ControlFlow::Break;
			};
			if popover.is_visible() {
				let mut borrowed = state.borrow_mut();
				let animated_list = std::mem::take(&mut borrowed.animated_list);
				drop(borrowed);
				let mut rest_list = Vec::new();
				let mut seen = HashSet::new();
				for (weak, id, name) in animated_list {
					let Some(picture) = weak.upgrade() else {
						continue;
					};
					if seen.insert((picture.as_ptr() as usize, id)) == false {
						continue;
					}
					if picture.widget_name().as_str() != name {
						continue;
					}
					if let Some(animation) = emoji_animation(id) {
						let texture = animation.texture();
						let current = picture.paintable();
						if current.as_ref().map(|p| p.as_ptr())
							!= Some(texture.upcast_ref::<gdk::Paintable>().as_ptr())
						{
							picture.set_paintable(Some(texture));
						}
					}
					rest_list.push((weak, id, name));
				}
				state.borrow_mut().animated_list.extend(rest_list);
			}
			glib::ControlFlow::Continue
		});
	}

	EMOJI_PICKER_POPOVER.with(|stored| {
		*stored.borrow_mut() = Some(popover.clone());
	});
	popover
}

fn show_entry_plus_menu(app: &SharedApp, button: &gtk::Button) {
	let app_attach = app.clone();
	show_popover_menu(
		button,
		None,
		vec![(
			"ファイルを添付",
			true,
			Box::new(move || choose_attach_files(&app_attach)) as Box<dyn Fn()>,
		)],
	);
}

fn show_create_menu(app: &SharedApp, button: &gtk::Button) {
	let app_create = app.clone();
	let app_join = app.clone();
	show_popover_menu(
		button,
		None,
		vec![
			(
				"グループを作成",
				true,
				Box::new(move || {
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
				}) as Box<dyn Fn()>,
			),
			(
				"グループに参加申請",
				true,
				Box::new(move || {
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
				}) as Box<dyn Fn()>,
			),
		],
	);
}

fn show_left_header_menu(app: &SharedApp, button: &gtk::Button) {
	let is_home = app.borrow().current_is_home;
	let app_copy_id = app.clone();
	let button_clone = button.clone();
	let app_room = app.clone();
	let app_request = app.clone();
	show_popover_menu(
		button,
		None,
		vec![
			(
				"グループIDをコピー",
				is_home == false,
				Box::new(move || {
					let (is_home, group_id) = {
						let borrowed = app_copy_id.borrow();
						(borrowed.current_is_home, borrowed.current_group_id)
					};
					if is_home {
						return;
					}
					button_clone
						.clipboard()
						.set_text(&group_id.to_string());
				}) as Box<dyn Fn()>,
			),
			(
				"部屋を作成",
				true,
				Box::new(move || {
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
									Some(net::dict_of(vec![(
										"NAME",
										Value::String(name),
									)])),
								),
							)
						});
					}
				}) as Box<dyn Fn()>,
			),
			(
				"承認待ち一覧 (オーナー)",
				true,
				Box::new(move || {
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
				}) as Box<dyn Fn()>,
			),
		],
	);
}

//---------- ジョブ結果処理 ----------
fn handle_job(app: &SharedApp, job: Job) {
	match job {
		Job::DmList(result, ack_list) => match result {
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
				apply_ack_list(&mut borrowed, None, &ack_list);
				borrowed.rebuild_left_list();
				//ホームで最後に開いていたDMを開く
				let restore = if borrowed.current_is_home
					&& borrowed.current_room_id.is_none()
				{
					borrowed.db.history_dm_get().and_then(|room_id| {
						borrowed
							.dm_list_data
							.iter()
							.find(|dm| dm.room_id == room_id)
							.map(|dm| (dm.room_id, borrowed.display_name(dm.user_id)))
					})
				} else {
					None
				};
				drop(borrowed);
				if let Some((room_id, title)) = restore {
					open_room(app, room_id, &title);
				}
			}
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::GroupList(result, ack_map_list) => match result {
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
				for (group_id, ack_list) in &ack_map_list {
					apply_ack_list(&mut borrowed, Some(*group_id), ack_list);
				}
				borrowed.rebuild_group_bar(app);
				borrowed.rebuild_left_list();
			}
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::RoomList(group_id, result, ack_list) => match result {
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
				apply_ack_list(&mut borrowed, Some(group_id), &ack_list);
				borrowed.rebuild_left_list();
				borrowed.rebuild_group_bar(app);
				//このグループで最後に開いていた部屋を開く
				let restore = if borrowed.current_room_id.is_none() {
					borrowed
						.db
						.history_group_get(group_id)
						.and_then(|room_id| {
							borrowed
								.room_list_data
								.iter()
								.find(|room| room.id == room_id)
								.map(|room| (room.id, room.name.clone()))
						})
				} else {
					None
				};
				drop(borrowed);
				if let Some((room_id, title)) = restore {
					open_room(app, room_id, &title);
				}
			}
			Err(detail) => show_error(&app.borrow(), &detail),
		},
		Job::AckUpdate(room_id, result) => match result {
			Ok(_) => {
				let mut borrowed = app.borrow_mut();
				borrowed.unread.remove(&room_id);
				if let Some(group_id) = borrowed.room_group_map.get(&room_id).copied() {
					if let Some(set) = borrowed.group_unread_room_map.get_mut(&group_id) {
						set.remove(&room_id);
					}
				}
				borrowed.rebuild_left_list();
				borrowed.rebuild_group_bar(app);
			}
			//既読更新の失敗は致命的でないので、ダイアログは出さずログだけ残す
			Err(detail) => {
				app.borrow()
					.db
					.log("warn", &format!("既読更新に失敗: {}", detail));
			}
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
					let mut anchor_generation = 0;
					if initial == false {
						anchor_generation = capture_scroll_anchor(app);
						app.borrow_mut().inserting_older = true;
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
						borrowed.loading_initial = false;
					}
					//遡っていた位置へ戻る途中なら、アンカーのメッセージが
					//表示範囲に入るまで過去を読み続け、入ったらそこへ合わせる
					let restore = app.borrow().restore_scroll;
					if let Some((restore_room_id, message_id, offset)) = restore {
						if restore_room_id == room_id {
							let anchor_row = app
								.borrow()
								.rows
								.iter()
								.find(|row| row.message_id == message_id)
								.map(|row| row.row.clone());
							match anchor_row {
								Some(row) => {
									app.borrow_mut().restore_scroll = None;
									let generation = set_scroll_anchor(app, row, offset);
									schedule_scroll_anchor_restore(app, generation);
								}
								None => {
									if app.borrow().no_older {
										//アンカーがもう無い。記録を消して一番下へ
										app.borrow_mut().restore_scroll = None;
										app.borrow().db.history_scroll_delete(room_id);
										scroll_to_bottom(app);
									} else {
										load_history(app, false);
									}
								}
							}
							if initial {
								flush_pending_event_list(app);
							}
						} else if initial {
							scroll_to_bottom(app);
							flush_pending_event_list(app);
						}
					} else if initial {
						scroll_to_bottom(app);
						flush_pending_event_list(app);
					} else if inserted_count > 0 {
						schedule_scroll_anchor_restore(app, anchor_generation);
					} else {
						*app.borrow().pending_scroll_anchor.borrow_mut() = None;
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
		Job::UploadProgress(token, sent, total) => {
			let borrowed = app.borrow();
			if let Some(row) = borrowed.rows.iter().find(|r| r.dummy_token == token) {
				let percent = (sent * 100).checked_div(total).unwrap_or(100);
				let head = format!(
					"{}  アップロード中… {}% ({}/{})",
					borrowed.display_name(borrowed.self_user_id),
					percent,
					format_size(sent),
					format_size(total)
				);
				set_selectable_label_text(&row.head, &head);
			}
		}
		Job::FileImage(file_id, data) => {
			let row_index_list: Vec<usize> = {
				let mut borrowed = app.borrow_mut();
				borrowed.file_image_fetching.remove(&file_id);
				let (pixbuf, animation) = match data {
					Some(FileImageData::GifPath(path)) => {
						//先頭フレームだけストリーミングで取り出し、再生はパスで
						let mut player = GifStreamPlayer::new(
							path.clone(),
							Some((ATTACH_IMAGE_MAX_WIDTH, ATTACH_IMAGE_MAX_HEIGHT)),
						);
						let mut frame = None;
						for _ in 0..200 {
							frame = player.tick();
							if frame.is_some() {
								break;
							}
						}
						(frame, Some(path))
					}
					Some(FileImageData::ImagePath(path)) => {
						(
							decode_image_file_scaled(
								&path,
								ATTACH_IMAGE_MAX_WIDTH,
								ATTACH_IMAGE_MAX_HEIGHT,
							),
							None,
						)
					}
					Some(FileImageData::Bytes(data)) => {
						use gdk_pixbuf::prelude::PixbufLoaderExt;
						let loader = scaled_pixbuf_loader(
							ATTACH_IMAGE_MAX_WIDTH,
							ATTACH_IMAGE_MAX_HEIGHT,
						);
						let loaded = loader.write(&data).is_ok()
							&& loader.close().is_ok();
						if loaded {
							(loader.pixbuf(), None)
						} else {
							(None, None)
						}
					}
					None => (None, None),
				};
				if let Some(animation) = animation {
					borrowed.file_animation_cache.insert(file_id, animation);
				}
				borrowed.file_image_cache.insert(file_id, pixbuf);
				borrowed
					.rows
					.iter()
					.enumerate()
					.filter(|(_, row)| row.file_list.iter().any(|file| file.id == file_id))
					.map(|(index, _)| index)
					.collect()
			};
			//表示中より上の行で高さが変わると見ている場所がずれるため、
			//下端張り付きでないときはアンカーで位置を保つ
			let anchor_generation = if app.borrow().stick_to_bottom.get() {
				None
			} else {
				Some(capture_scroll_anchor(app))
			};
			for row_index in row_index_list {
				refresh_row_files(app, row_index);
			}
			if let Some(generation) = anchor_generation {
				schedule_scroll_anchor_restore(app, generation);
			}
		}
		Job::FileHead(file_id, data) => {
			let row_index_list: Vec<usize> = {
				let mut borrowed = app.borrow_mut();
				borrowed.file_head_fetching.remove(&file_id);
				borrowed.file_head_cache.insert(file_id, data);
				borrowed
					.rows
					.iter()
					.enumerate()
					.filter(|(_, row)| row.file_list.iter().any(|file| file.id == file_id))
					.map(|(index, _)| index)
					.collect()
			};
			//表示中より上の行で高さが変わると見ている場所がずれるため、
			//下端張り付きでないときはアンカーで位置を保つ
			let anchor_generation = if app.borrow().stick_to_bottom.get() {
				None
			} else {
				Some(capture_scroll_anchor(app))
			};
			for row_index in row_index_list {
				refresh_row_files(app, row_index);
			}
			if let Some(generation) = anchor_generation {
				schedule_scroll_anchor_restore(app, generation);
			}
		}
		Job::EmojiImage(emoji_id, data) => {
			let pixbuf = data.and_then(|data| {
				use gdk_pixbuf::prelude::PixbufLoaderExt;
				let loader =
					scaled_pixbuf_loader(EMOJI_DISPLAY_SIZE * 8, EMOJI_DISPLAY_SIZE);
				if loader.write(&data).is_ok() && loader.close().is_ok() {
					loader.pixbuf()
				} else {
					None
				}
			});
			EMOJI_IMAGE_CACHE.with(|cache| {
				cache.borrow_mut().insert(emoji_id, pixbuf);
			});
			EMOJI_TEXTURE_CACHE.with(|cache| {
				cache.borrow_mut().remove(&emoji_id);
			});
			let row_index_list: Vec<usize> = {
				let mut borrowed = app.borrow_mut();
				borrowed.emoji_image_fetching.remove(&emoji_id);
				let token = format!(":{}:", emoji_id);
				borrowed
					.rows
					.iter()
					.enumerate()
					.filter(|(_, row)| row.text.contains(&token))
					.map(|(index, _)| index)
					.collect()
			};
			for row_index in row_index_list {
				refresh_message_body(app, row_index);
			}
			if app.borrow().stick_to_bottom.get() {
				scroll_to_bottom(app);
			}
		}
		Job::EmojiAnimation(emoji_id, frames) => {
			EMOJI_ANIMATION_FETCHING.with(|set| {
				set.borrow_mut().remove(&emoji_id);
			});
			let animation = frames.map(build_emoji_animation);
			EMOJI_ANIMATION_CACHE.with(|cache| {
				cache.borrow_mut().insert(emoji_id, animation);
			});
			let row_index_list: Vec<usize> = {
				let borrowed = app.borrow();
				let token = format!(":{}:", emoji_id);
				borrowed
					.rows
					.iter()
					.enumerate()
					.filter(|(_, row)| row.text.contains(&token))
					.map(|(index, _)| index)
					.collect()
			};
			for row_index in row_index_list {
				refresh_message_body(app, row_index);
			}
			if app.borrow().stick_to_bottom.get() {
				scroll_to_bottom(app);
			}
		}
		Job::Send(token, file_list, result) => match result {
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
					if entry_text(&borrowed.entry).is_empty() {
						set_entry_text(&borrowed.entry, &text);
					}
				}
				if file_list.is_empty() == false {
					let mut borrowed = app.borrow_mut();
					let mut restored = file_list;
					restored.append(&mut borrowed.pending_file_list);
					borrowed.pending_file_list = restored;
				}
				refresh_pending_file_bar(app);
				show_error(&app.borrow(), &detail);
			}
		},
		Job::Edit(_room_id, message_id, _edited_text, original_text, result) => {
			if let Err(detail) = result {
				//元の本文・表示へ戻す
				{
					let mut borrowed = app.borrow_mut();
					let self_user_id = borrowed.self_user_id;
					for row in borrowed.rows.iter_mut() {
						if row.dummy_token == 0 && row.message_id == message_id {
							row.text = original_text.clone();
							let _ = render_message_body(&row.body, &row.body_link_list, &original_text);
							refresh_mention_highlight(row, self_user_id);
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
		Job::Profile(user_id, name, uid, icon_data) => {
			{
				let mut borrowed = app.borrow_mut();
				let icon = icon_data.and_then(|data| {
					//表示は最大40pxなので、原寸でデコードして保持しない。
					//高解像度アイコンでも128pxへ縮小しながら読む
					let loader = scaled_pixbuf_loader(128, 128);
					loader.write(&data).ok()?;
					loader.close().ok()?;
					loader.pixbuf()
				});
				let entry = borrowed.profile_map.entry(user_id).or_insert(Profile {
					name: None,
					uid: None,
					icon: None,
					fetching: false,
				});
				entry.fetching = false;
				if name.is_some() {
					entry.name = name;
				}
				if uid.is_some() {
					entry.uid = uid;
				}
				if icon.is_some() {
					entry.icon = icon;
				}
			}
			//UIDが分かったらメンション表示(<@内部ID>→@UID)へ反映する
			if let Some(uid) = app
				.borrow()
				.profile_map
				.get(&user_id)
				.and_then(|profile| profile.uid.clone())
			{
				mention::register_display_uid(user_id, &uid);
				let needle = format!("<@{}>", user_id);
				let mut index_list: Vec<usize> = Vec::new();
				for (index, row) in app.borrow().rows.iter().enumerate() {
					if row.text.contains(&needle) {
						index_list.push(index);
					}
				}
				for index in index_list {
					refresh_message_body(app, index);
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
				pack_start(&hbox, &label, true, true, 0);
				pack_start(&hbox, &accept_button, false, false, 0);
				pack_start(&hbox, &reject_button, false, false, 0);
				row.set_child(Some(&hbox));
				list.append(&row);
			}
		}
	}
	if has_any == false {
		content.append(&gtk::Label::new(Some("承認待ちはありません")));
	} else {
		content.append(&list);
	}
	let modal_depth = app.borrow().modal_depth.clone();
	modal_depth.set(modal_depth.get() + 1);
	run_dialog(&dialog);
	modal_depth.set(modal_depth.get() - 1);
	dialog.destroy();
}

//---------- 設定ウィンドウ ----------
//設定を反映して保存する。保存に失敗したら統一エラー表示で知らせる
//(その場の反映自体は済んでいる)
//フォント選択肢。(表示名, font-family値)。
//一番上に同梱のUDEV(全角スペース可視化版と通常版)を置く
fn font_choice_list(app: &App) -> Vec<(String, String)> {
	let mut choice_list = vec![
		(
			"UDEV Gothic（全角スペース可視化）".to_string(),
			"UDEV Gothic".to_string(),
		),
		("UDEV Gothic".to_string(), "UDEV Gothic HS".to_string()),
	];
	if let Some(font_map) = app.window.pango_context().font_map() {
		let mut family_list: Vec<String> = font_map
			.list_families()
			.iter()
			.map(|family| family.name().to_string())
			.filter(|name| name != "UDEV Gothic" && name != "UDEV Gothic HS")
			.collect();
		family_list.sort();
		family_list.dedup();
		for family in family_list {
			choice_list.push((family.clone(), family));
		}
	}
	choice_list
}

//テーマ選択肢。(表示名, 値)。値は"AuroraGlass"か"system"かgtk.cssのパス。
//Linuxのテーマフォルダ(~/.themes等)からgtk-4.0/gtk.cssを持つものを拾う
fn theme_choice_list() -> Vec<(String, String)> {
	let mut choice_list = vec![
		("AuroraGlass".to_string(), "AuroraGlass".to_string()),
		("システム".to_string(), "system".to_string()),
	];
	let mut dir_list: Vec<std::path::PathBuf> = Vec::new();
	if let Some(home) = std::env::var_os("HOME") {
		dir_list.push(std::path::PathBuf::from(&home).join(".themes"));
		dir_list.push(
			std::path::PathBuf::from(&home)
				.join(".local")
				.join("share")
				.join("themes"),
		);
	}
	if let Some(data_dirs) = std::env::var_os("XDG_DATA_DIRS") {
		for dir in std::env::split_paths(&data_dirs) {
			dir_list.push(dir.join("themes"));
		}
	}
	dir_list.push(std::path::PathBuf::from("/usr/share/themes"));
	let mut theme_list: Vec<(String, String)> = Vec::new();
	for dir in dir_list {
		if let Ok(entry_list) = std::fs::read_dir(&dir) {
			for entry in entry_list.flatten() {
				let css_path = entry.path().join("gtk-4.0").join("gtk.css");
				if css_path.is_file() {
					if let Some(name) = entry.file_name().to_str() {
						theme_list.push((
							name.to_string(),
							css_path.display().to_string(),
						));
					}
				}
			}
		}
	}
	theme_list.sort();
	theme_list.dedup_by(|a, b| a.0 == b.0);
	choice_list.extend(theme_list);
	choice_list
}

//テーマのプレビュー。枠内のミニチュアUIにだけそのテーマのCSSを適用する。
//StyleContextへプロバイダを足す形なので、アプリ全体には影響しない
fn theme_preview_widget(theme_value: &str, background_css: &str) -> gtk::Widget {
	let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
	root.add_css_class("background");
	root.set_size_request(192, 120);
	root.set_margin_start(4);
	root.set_margin_end(4);
	root.set_margin_top(4);
	root.set_margin_bottom(4);
	//上バー
	let top = gtk::Box::new(gtk::Orientation::Horizontal, 4);
	for i in 0..4 {
		let button = gtk::Button::with_label(["⌂", "る", "開", "+"][i]);
		button.set_size_request(22, 22);
		if i == 1 {
			button.set_widget_name("group-icon-selected");
		} else {
			button.set_widget_name("group-icon");
		}
		top.append(&button);
	}
	root.append(&top);
	let body = gtk::Box::new(gtk::Orientation::Horizontal, 4);
	body.set_vexpand(true);
	//部屋一覧
	let list = gtk::ListBox::new();
	list.set_widget_name("left-list");
	list.set_size_request(72, -1);
	for name in ["# general", "# 開発", "# 雑談"] {
		let row = gtk::ListBoxRow::new();
		let label = gtk::Label::new(Some(name));
		label.set_halign(gtk::Align::Start);
		row.set_child(Some(&label));
		list.append(&row);
	}
	list.select_row(list.row_at_index(1).as_ref());
	body.append(&list);
	//チャットと入力欄
	let right = gtk::Box::new(gtk::Orientation::Vertical, 4);
	right.set_hexpand(true);
	let title = gtk::Label::new(Some("# 開発"));
	title.set_widget_name("chat-title");
	title.set_halign(gtk::Align::Start);
	right.append(&title);
	for text in ["るみ: こんにちは", "藍: やっほー"] {
		let label = gtk::Label::new(Some(text));
		label.set_halign(gtk::Align::Start);
		right.append(&label);
	}
	let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
	spacer.set_vexpand(true);
	right.append(&spacer);
	let entry_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
	let entry = gtk::Entry::new();
	entry.set_placeholder_text(Some("メッセージ"));
	entry.set_hexpand(true);
	entry_row.append(&entry);
	entry_row.append(&gtk::Button::with_label("送信"));
	right.append(&entry_row);
	body.append(&right);
	root.append(&body);
	//枠内だけにテーマを適用する。まず現在のテーマの影響を消す
	let reset = gtk::CssProvider::new();
	reset.load_from_data(
		"* { background-image: none; background-color: transparent; \
		 color: #222; border: none; box-shadow: none; font-size: 10px; } \
		 button { background-color: #eee; border: 1px solid #bbb; \
		 border-radius: 4px; padding: 2px 6px; } \
		 entry { background-color: #fff; border: 1px solid #bbb; \
		 border-radius: 4px; padding: 2px 6px; } \
		 list, row { background-color: transparent; } \
		 row:selected { background-color: #3584e4; color: #fff; }",
	);
	apply_css_provider_recursive(&root.clone().upcast(), &reset);
	//サムネの背景は今設定してる背景にする
	if background_css.is_empty() == false {
		let background_provider = gtk::CssProvider::new();
		background_provider.load_from_data(background_css);
		root.style_context().add_provider(
			&background_provider,
			gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 3,
		);
	}
	if theme_value != "system" {
		let provider = gtk::CssProvider::new();
		if theme_value == "AuroraGlass" {
			provider.load_from_data(include_str!("aurora_glass.css"));
		} else {
			//Yaru等、リソースimportが解決できないテーマの警告を抑える
			provider.connect_parsing_error(|_, _, _| {});
			provider.load_from_path(theme_value);
		}
		apply_css_provider_recursive(&root.clone().upcast(), &provider);
	}
	root.upcast()
}

fn apply_css_provider_recursive(widget: &gtk::Widget, provider: &gtk::CssProvider) {
	widget
		.style_context()
		.add_provider(provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 2);
	for child in children_of(widget) {
		apply_css_provider_recursive(&child, provider);
	}
}

fn apply_theme(app: &SharedApp, theme_name: &str) {
	let (css_provider, db) = {
		let mut borrowed = app.borrow_mut();
		borrowed.theme_name = theme_name.to_string();
		(borrowed.theme_css.clone(), borrowed.db.clone())
	};
	match theme_name {
		"AuroraGlass" => {
			css_provider.load_from_data(include_str!("aurora_glass.css"));
			plate::set_enabled(true);
		}
		"system" => {
			css_provider.load_from_data("");
			plate::set_enabled(false);
		}
		path => {
			css_provider.connect_parsing_error(|_, _, _| {});
			css_provider.load_from_path(path);
			plate::set_enabled(false);
		}
	}
	if let Some(display) = gdk::Display::default() {
		gtk::style_context_add_provider_for_display(
			&display,
			&css_provider,
			gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
		);
	}
	let _ = db.setting_set("theme", theme_name);
	//PLATEの描き直し
	app.borrow().window.queue_draw();
}

fn apply_group_icon_shape(app: &SharedApp, shape: &str) {
	let (css_provider, db) = {
		let mut borrowed = app.borrow_mut();
		borrowed.group_icon_shape = shape.to_string();
		(borrowed.group_icon_css.clone(), borrowed.db.clone())
	};
	let radius = if shape == "square" { "5px" } else { "999px" };
	css_provider.load_from_data(&format!(
		"#group-icon, #group-icon-selected {{ border-radius: {radius}; }}"
	));
	if let Some(display) = gdk::Display::default() {
		gtk::style_context_add_provider_for_display(
			&display,
			&css_provider,
			gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
		);
	}
	let _ = db.setting_set("group_icon_shape", shape);
}

fn parse_hex_color(text: &str) -> (f64, f64, f64) {
	let text = text.trim_start_matches('#');
	if text.len() == 6 {
		let parse = |range: std::ops::Range<usize>| {
			u8::from_str_radix(&text[range], 16).unwrap_or(255) as f64 / 255.0
		};
		(parse(0..2), parse(2..4), parse(4..6))
	} else {
		(0.96, 0.98, 0.98)
	}
}

fn color_to_hex(color: gdk::RGBA) -> String {
	format!(
		"#{:02X}{:02X}{:02X}",
		(color.red() * 255.0) as u8,
		(color.green() * 255.0) as u8,
		(color.blue() * 255.0) as u8
	)
}

//背景設定のCSS。selectorはwindowか.background(テーマサムネ用)
fn background_css_text(db: &db::Db, selector: &str) -> String {
	let kind = db
		.setting_get("background_type")
		.unwrap_or_else(|| "default".to_string());
	let color1 = db
		.setting_get("background_color1")
		.unwrap_or_else(|| "#FED6E3".to_string());
	let color2 = db
		.setting_get("background_color2")
		.unwrap_or_else(|| "#A8EDEA".to_string());
	let image = db.setting_get("background_image").unwrap_or_default();
	match kind.as_str() {
		"solid" => format!("{selector} {{ background: {color1}; }}"),
		"gradient" => format!(
			"{selector} {{ background: linear-gradient(135deg, {color1}, {color2}); }}"
		),
		"image" if image.is_empty() == false => {
			//パスをそのまま埋めると空白・#・%やWindowsの
			//ドライブレター・バックスラッシュでURLが壊れる
			let uri = glib::filename_to_uri(&image, None)
				.map(|uri| uri.to_string())
				.unwrap_or_else(|_| format!("file://{image}"));
			format!(
				"{selector} {{ background-image: url(\"{uri}\"); \
				 background-size: cover; background-position: center; }}"
			)
		}
		_ => String::new(),
	}
}

//背景設定を適用する。種類はdefault/solid/gradient/image
fn apply_background(app: &SharedApp) {
	let (css_provider, db) = {
		let borrowed = app.borrow();
		(borrowed.background_css.clone(), borrowed.db.clone())
	};
	let kind = db
		.setting_get("background_type")
		.unwrap_or_else(|| "default".to_string());
	let color1 = db
		.setting_get("background_color1")
		.unwrap_or_else(|| "#FED6E3".to_string());
	let color2 = db
		.setting_get("background_color2")
		.unwrap_or_else(|| "#A8EDEA".to_string());
	let image = db.setting_get("background_image").unwrap_or_default();
	match kind.as_str() {
		"solid" => plate::set_background_solid(parse_hex_color(&color1)),
		"gradient" => plate::set_background_gradient(
			parse_hex_color(&color1),
			parse_hex_color(&color2),
		),
		"image" if image.is_empty() == false => {
			plate::set_background_image(Some(std::path::Path::new(&image)))
		}
		_ => plate::set_background_image(None),
	}
	css_provider.load_from_data(&background_css_text(&db, "#main-window"));
	if let Some(display) = gdk::Display::default() {
		gtk::style_context_add_provider_for_display(
			&display,
			&css_provider,
			gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
		);
	}
	app.borrow().window.queue_draw();
}

fn apply_font(app: &SharedApp, font_family: &str) {
	let (css_provider, db) = {
		let mut borrowed = app.borrow_mut();
		borrowed.font_family = font_family.to_string();
		(borrowed.font_css.clone(), borrowed.db.clone())
	};
	let escaped = font_family.replace('\\', "\\\\").replace('"', "\\\"");
	css_provider.load_from_data(&format!(
		"* {{ font-family: \"{}\", monospace; }}",
		escaped
	));
	if let Some(display) = gdk::Display::default() {
		gtk::style_context_add_provider_for_display(
			&display,
			&css_provider,
			gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
		);
	}
	let _ = db.setting_set("font_family", font_family);
}

fn apply_settings(app: &SharedApp, settings: Settings) {
	let db = {
		let mut borrowed = app.borrow_mut();
		borrowed.settings = settings;
		borrowed.db.clone()
	};
	if settings.save(&db) == false {
		show_error(&app.borrow(), "設定を保存できませんでした");
	}
}

//ディレクトリ配下の合計サイズ
fn dir_size(dir: &std::path::Path) -> u64 {
	let mut total = 0;
	if let Ok(entry_list) = std::fs::read_dir(dir) {
		for entry in entry_list.flatten() {
			if let Ok(metadata) = entry.metadata() {
				if metadata.is_dir() {
					total += dir_size(&entry.path());
				} else {
					total += metadata.len();
				}
			}
		}
	}
	total
}

fn settings_page_grid() -> gtk::Grid {
	let grid = gtk::Grid::new();
	grid.set_row_spacing(8);
	grid.set_column_spacing(12);
	grid.set_margin_start(12);
	grid.set_margin_end(12);
	grid.set_margin_top(12);
	grid.set_margin_bottom(12);
	grid.set_valign(gtk::Align::Start);
	grid
}

fn settings_row_label(text: &str) -> gtk::Label {
	let label = gtk::Label::new(Some(text));
	label.set_halign(gtk::Align::Start);
	label
}

fn show_settings(app: &SharedApp) {
	let window = gtk::Window::new();
	window.set_title(Some("設定"));
	window.set_default_size(480, 360);
	window.set_transient_for(Some(&app.borrow().window));
	let notebook = gtk::Notebook::new();

	//チャット:送信・改行キーの割り当て
	let chat_page = settings_page_grid();
	let send_dropdown = gtk::DropDown::from_strings(&send_key_label_list());
	send_dropdown.set_hexpand(true);
	let newline_dropdown = gtk::DropDown::from_strings(&newline_key_label_list());
	newline_dropdown.set_hexpand(true);
	{
		let settings = app.borrow().settings;
		send_dropdown.set_selected(send_key_index(settings.send_key));
		newline_dropdown.set_selected(newline_key_index(settings.newline_key));
	}
	chat_page.attach(&settings_row_label("送信"), 0, 0, 1, 1);
	chat_page.attach(&send_dropdown, 1, 0, 1, 1);
	chat_page.attach(&settings_row_label("改行"), 0, 1, 1, 1);
	chat_page.attach(&newline_dropdown, 1, 1, 1, 1);
	notebook.append_page(&chat_page, Some(&gtk::Label::new(Some("チャット"))));

	//外観:フォント選択
	let appearance_page = settings_page_grid();
	let font_choice_list = font_choice_list(&app.borrow());
	let font_label_list: Vec<&str> = font_choice_list
		.iter()
		.map(|(label, _)| label.as_str())
		.collect();
	let font_dropdown = gtk::DropDown::from_strings(&font_label_list);
	font_dropdown.set_hexpand(true);
	{
		let current = app.borrow().font_family.clone();
		let index = font_choice_list
			.iter()
			.position(|(_, value)| *value == current)
			.unwrap_or(0);
		font_dropdown.set_selected(index as u32);
	}
	appearance_page.attach(&settings_row_label("フォント"), 0, 0, 1, 1);
	appearance_page.attach(&font_dropdown, 1, 0, 1, 1);
	let theme_choice_list = theme_choice_list();
	//テーマは横スクロールのプレビューカードで選ぶ
	let theme_scroll = gtk::ScrolledWindow::new();
	theme_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
	theme_scroll.set_hexpand(true);
	let theme_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
	theme_box.set_margin_start(4);
	theme_box.set_margin_end(4);
	theme_box.set_margin_top(4);
	theme_box.set_margin_bottom(4);
	let current_theme = app.borrow().theme_name.clone();
	for (label, value) in &theme_choice_list {
		let card_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
		card_box.append(&theme_preview_widget(
			value,
			&background_css_text(&app.borrow().db, ".background"),
		));
		card_box.append(&gtk::Label::new(Some(label)));
		let card = gtk::Button::new();
		card.set_child(Some(&card_box));
		if *value == current_theme {
			card.set_widget_name("theme-card-selected");
		}
		let app_card = app.clone();
		let value = value.clone();
		let theme_box_weak = theme_box.downgrade();
		card.connect_clicked(move |clicked| {
			apply_theme(&app_card, &value);
			if let Some(theme_box) = theme_box_weak.upgrade() {
				for child in children_of(&theme_box) {
					child.set_widget_name("");
				}
			}
			clicked.set_widget_name("theme-card-selected");
		});
		theme_box.append(&card);
	}
	theme_scroll.set_child(Some(&theme_box));
	add_vertical_wheel_to_horizontal_scroll(&theme_scroll);
	appearance_page.attach(&settings_row_label("テーマ"), 0, 1, 1, 1);
	appearance_page.attach(&theme_scroll, 1, 1, 1, 1);
	let shape_dropdown = gtk::DropDown::from_strings(&["円", "四角"]);
	shape_dropdown.set_hexpand(true);
	shape_dropdown.set_selected(
		if app.borrow().group_icon_shape == "square" {
			1
		} else {
			0
		},
	);
	appearance_page.attach(
		&settings_row_label("グループアイコンの形状"),
		0,
		2,
		1,
		1,
	);
	appearance_page.attach(&shape_dropdown, 1, 2, 1, 1);
	{
		let app = app.clone();
		shape_dropdown.connect_selected_notify(move |dropdown| {
			apply_group_icon_shape(
				&app,
				if dropdown.selected() == 1 {
					"square"
				} else {
					"circle"
				},
			);
		});
	}
	//背景:既定・単色・グラデーション・画像
	let background_dropdown =
		gtk::DropDown::from_strings(&["既定", "単色", "グラデーション", "画像"]);
	background_dropdown.set_hexpand(true);
	let background_kind_list = ["default", "solid", "gradient", "image"];
	{
		let current = app
			.borrow()
			.db
			.setting_get("background_type")
			.unwrap_or_else(|| "default".to_string());
		let index = background_kind_list
			.iter()
			.position(|kind| *kind == current)
			.unwrap_or(0);
		background_dropdown.set_selected(index as u32);
	}
	appearance_page.attach(&settings_row_label("背景"), 0, 3, 1, 1);
	appearance_page.attach(&background_dropdown, 1, 3, 1, 1);
	{
		let app = app.clone();
		background_dropdown.connect_selected_notify(move |dropdown| {
			let kind =
				background_kind_list[dropdown.selected() as usize];
			let _ = app.borrow().db.setting_set("background_type", kind);
			apply_background(&app);
		});
	}
	let color_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
	for (key, default_color) in [
		("background_color1", "#FED6E3"),
		("background_color2", "#A8EDEA"),
	] {
		let color = parse_hex_color(
			&app.borrow()
				.db
				.setting_get(key)
				.unwrap_or_else(|| default_color.to_string()),
		);
		#[allow(deprecated)]
		let button = gtk::ColorButton::new();
		button.set_rgba(&gdk::RGBA::new(
			color.0 as f32,
			color.1 as f32,
			color.2 as f32,
			1.0,
		));
		let app_color = app.clone();
		button.connect_color_set(move |button| {
			let _ = app_color
				.borrow()
				.db
				.setting_set(key, &color_to_hex(button.rgba()));
			apply_background(&app_color);
		});
		color_box.append(&button);
	}
	appearance_page.attach(&settings_row_label("背景の色"), 0, 4, 1, 1);
	appearance_page.attach(&color_box, 1, 4, 1, 1);
	let image_button = gtk::Button::with_label("背景画像を選ぶ");
	appearance_page.attach(&settings_row_label("背景画像"), 0, 5, 1, 1);
	appearance_page.attach(&image_button, 1, 5, 1, 1);
	{
		let app = app.clone();
		image_button.connect_clicked(move |button| {
			let dialog = gtk::FileChooserNative::new(
				Some("背景画像を選ぶ"),
				button
					.root()
					.and_then(|root| root.downcast::<gtk::Window>().ok())
					.as_ref(),
				gtk::FileChooserAction::Open,
				Some("開く"),
				Some("キャンセル"),
			);
			let app_dialog = app.clone();
			dialog.connect_response(move |dialog, response| {
				if response == gtk::ResponseType::Accept {
					if let Some(path) =
						dialog.file().and_then(|file| file.path())
					{
						let _ = app_dialog.borrow().db.setting_set(
							"background_image",
							&path.display().to_string(),
						);
						let _ = app_dialog
							.borrow()
							.db
							.setting_set("background_type", "image");
						apply_background(&app_dialog);
					}
				}
			});
			dialog.show();
		});
	}
	notebook.append_page(
		&appearance_page,
		Some(&gtk::Label::new(Some("外観"))),
	);
	//タブの順番は外観・チャット・キャッシュ・情報
	notebook.reorder_child(&appearance_page, Some(0));
	{
		let app = app.clone();
		font_dropdown.connect_selected_notify(move |dropdown| {
			if let Some((_, value)) =
				font_choice_list.get(dropdown.selected() as usize)
			{
				apply_font(&app, value);
			}
		});
	}

	//競合解消でもう片方のプルダウンを動かすとき、変更通知が
	//再入しないようにするためのガード
	let updating = Rc::new(Cell::new(false));
	let sync_dropdown_list = {
		let send_dropdown = send_dropdown.clone();
		let newline_dropdown = newline_dropdown.clone();
		let updating = updating.clone();
		move |settings: Settings| {
			updating.set(true);
			send_dropdown.set_selected(send_key_index(settings.send_key));
			newline_dropdown.set_selected(newline_key_index(settings.newline_key));
			updating.set(false);
		}
	};
	{
		let app = app.clone();
		let updating = updating.clone();
		let sync_dropdown_list = sync_dropdown_list.clone();
		send_dropdown.connect_selected_notify(move |dropdown| {
			if updating.get() {
				return;
			}
			let settings = app
				.borrow()
				.settings
				.with_send_key(send_key_from_index(dropdown.selected()));
			sync_dropdown_list(settings);
			apply_settings(&app, settings);
		});
	}
	{
		let app = app.clone();
		let updating = updating.clone();
		newline_dropdown.connect_selected_notify(move |dropdown| {
			if updating.get() {
				return;
			}
			let settings = app
				.borrow()
				.settings
				.with_newline_key(newline_key_from_index(dropdown.selected()));
			sync_dropdown_list(settings);
			apply_settings(&app, settings);
		});
	}

	//キャッシュ:使用量とクリア
	let cache_page = settings_page_grid();
	let cache_size_label = gtk::Label::new(None);
	cache_size_label.set_halign(gtk::Align::Start);
	let update_cache_size = {
		let cache_size_label = cache_size_label.clone();
		move || {
			cache_size_label.set_text(&format_size(dir_size(&net::cache_dir())));
		}
	};
	update_cache_size();
	let cache_clear_button = gtk::Button::with_label("キャッシュをクリア");
	{
		let app = app.clone();
		let update_cache_size = update_cache_size.clone();
		cache_clear_button.connect_clicked(move |_| {
			let _ = std::fs::remove_dir_all(net::cache_dir());
			app.borrow().db.cache_clear_record();
			app.borrow().db.log("info", "キャッシュをクリア");
			//メモリ上の画像キャッシュも捨てて再取得させる
			let mut borrowed = app.borrow_mut();
			borrowed.file_image_cache.clear();
			borrowed.file_texture_cache.clear();
			borrowed.file_animation_cache.clear();
			borrowed.file_head_cache.clear();
			drop(borrowed);
			update_cache_size();
		});
	}
	cache_page.attach(&settings_row_label("キャッシュ使用量"), 0, 0, 1, 1);
	cache_page.attach(&cache_size_label, 1, 0, 1, 1);
	cache_page.attach(&cache_clear_button, 1, 1, 1, 1);
	notebook.append_page(&cache_page, Some(&gtk::Label::new(Some("キャッシュ"))));

	//情報:アプリバージョン
	let info_page = settings_page_grid();
	let version_label = gtk::Label::new(Some(env!("CARGO_PKG_VERSION")));
	version_label.set_halign(gtk::Align::Start);
	version_label.set_selectable(true);
	info_page.attach(&settings_row_label("アプリバージョン"), 0, 0, 1, 1);
	info_page.attach(&version_label, 1, 0, 1, 1);
	notebook.append_page(&info_page, Some(&gtk::Label::new(Some("情報"))));

	//設定画面もPLATEに載せてテーマを適用する
	let plate = plate::Plate::new(gtk::Orientation::Vertical, 0);
	plate.set_use_custom_background(false);
	plate.set_margin_start(10);
	plate.set_margin_end(10);
	plate.set_margin_top(10);
	plate.set_margin_bottom(10);
	notebook.set_vexpand(true);
	pack_start(plate.upcast_ref::<gtk::Box>(), &notebook, true, true, 0);
	window.set_child(Some(&plate));
	window.present();
}

//---------- 起動・UI構築 ----------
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
	let response = run_dialog(&dialog);
	dialog.destroy();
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


//同梱フォント(UDEV Gothic)の置き場所を探す。
//配布物ではshare/fonts、開発時のcargo runではリポジトリ直下のasset/font
fn bundled_font_dir(
	root_list: &[std::path::PathBuf],
	exe_dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
	let mut candidate_list: Vec<std::path::PathBuf> = root_list
		.iter()
		.map(|root| root.join("share").join("fonts"))
		.collect();
	candidate_list.push(
		exe_dir
			.join("..")
			.join("..")
			.join("asset")
			.join("font"),
	);
	candidate_list.push(exe_dir.join("fonts"));
	candidate_list
		.into_iter()
		.find(|dir| dir.join("UDEVGothic-Regular.ttf").is_file())
}

#[cfg(not(target_os = "macos"))]
fn xml_escape(text: &str) -> String {
	text.replace('&', "&amp;")
		.replace('<', "&lt;")
		.replace('>', "&gt;")
		.replace('"', "&quot;")
}

//同梱フォントをPango/fontconfigから見つけられるようにする。
//macOSのPangoはCoreText経由のため、プロセス内登録が要る。
//WindowsはGDIへの私的登録とfontconfigの両方へ教える。
//Linuxはfontconfigへ同梱ディレクトリを足した設定を生成する
//(システム側の設定はincludeでそのまま使う)
fn setup_bundled_font(
	config: &Config,
	root: Option<&std::path::Path>,
	font_dir: &std::path::Path,
) {
	#[cfg(target_os = "macos")]
	register_font_macos(font_dir);
	#[cfg(windows)]
	register_font_windows(font_dir);
	#[cfg(not(target_os = "macos"))]
	{
		if std::env::var_os("FONTCONFIG_FILE").is_some()
			|| std::env::var_os("FONTCONFIG_PATH").is_some()
		{
			return;
		}
		let mut include_list: Vec<std::path::PathBuf> = Vec::new();
		if let Some(root) = root {
			include_list.push(root.join("etc").join("fonts").join("fonts.conf"));
		}
		include_list.push(std::path::PathBuf::from("/etc/fonts/fonts.conf"));
		let mut text = String::from(
			"<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"fonts.dtd\">\n<fontconfig>\n",
		);
		text.push_str(&format!(
			"\t<dir>{}</dir>\n",
			xml_escape(&font_dir.display().to_string().replace('\\', "/"))
		));
		for include in include_list {
			if include.is_file() {
				text.push_str(&format!(
					"\t<include ignore_missing=\"yes\">{}</include>\n",
					xml_escape(&include.display().to_string().replace('\\', "/"))
				));
			}
		}
		let cache_dir = config.config_dir.join("fontconfig-cache");
		let _ = std::fs::create_dir_all(&cache_dir);
		text.push_str(&format!(
			"\t<cachedir>{}</cachedir>\n</fontconfig>\n",
			xml_escape(&cache_dir.display().to_string().replace('\\', "/"))
		));
		let generated = config.config_dir.join("fonts.conf");
		if std::fs::write(&generated, text).is_ok() {
			std::env::set_var("FONTCONFIG_FILE", &generated);
		}
	}
	#[cfg(target_os = "macos")]
	let _ = (config, root);
}

#[cfg(target_os = "macos")]
fn register_font_macos(font_dir: &std::path::Path) {
	#[link(name = "CoreFoundation", kind = "framework")]
	#[link(name = "CoreText", kind = "framework")]
	extern "C" {
		fn CFURLCreateFromFileSystemRepresentation(
			allocator: *const std::ffi::c_void,
			buffer: *const u8,
			buf_len: isize,
			is_directory: u8,
		) -> *mut std::ffi::c_void;
		fn CFRelease(cf: *const std::ffi::c_void);
		fn CTFontManagerRegisterFontsForURL(
			font_url: *const std::ffi::c_void,
			scope: u32,
			error: *mut *mut std::ffi::c_void,
		) -> u8;
	}
	//kCTFontManagerScopeProcess
	const SCOPE_PROCESS: u32 = 1;
	let entry_list = match std::fs::read_dir(font_dir) {
		Ok(entry_list) => entry_list,
		Err(_) => return,
	};
	for entry in entry_list.flatten() {
		let path = entry.path();
		if path.extension().map(|ext| ext == "ttf") == Some(true) {
			let path_text = path.display().to_string();
			unsafe {
				let url = CFURLCreateFromFileSystemRepresentation(
					std::ptr::null(),
					path_text.as_ptr(),
					path_text.len() as isize,
					0,
				);
				if url.is_null() == false {
					CTFontManagerRegisterFontsForURL(
						url,
						SCOPE_PROCESS,
						std::ptr::null_mut(),
					);
					CFRelease(url);
				}
			}
		}
	}
}

#[cfg(windows)]
fn register_font_windows(font_dir: &std::path::Path) {
	#[link(name = "gdi32")]
	extern "system" {
		fn AddFontResourceExW(
			name: *const u16,
			flags: u32,
			reserved: *mut std::ffi::c_void,
		) -> i32;
	}
	//FR_PRIVATE: このプロセスだけに見える登録
	const FR_PRIVATE: u32 = 0x10;
	let entry_list = match std::fs::read_dir(font_dir) {
		Ok(entry_list) => entry_list,
		Err(_) => return,
	};
	for entry in entry_list.flatten() {
		let path = entry.path();
		if path.extension().map(|ext| ext == "ttf") == Some(true) {
			use std::os::windows::ffi::OsStrExt;
			let wide: Vec<u16> = path
				.as_os_str()
				.encode_wide()
				.chain(std::iter::once(0))
				.collect();
			unsafe {
				AddFontResourceExW(wide.as_ptr(), FR_PRIVATE, std::ptr::null_mut());
			}
		}
	}
}

//成果物に同梱したGTK実行時データ(スキーマ・pixbufローダー・
//プラットフォームIMはGTK4ではlibgtk本体組み込みのため同梱不要。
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
	let root = match root_list.iter().find(|root| {
		root.join("share").join("glib-2.0").is_dir()
			|| root.join("share").join("fonts").is_dir()
	}) {
		Some(root) => root.clone(),
		None => {
			//同梱データが無い開発時でも、リポジトリ直下の
			//asset/fontだけは使えるようにする
			if let Some(font_dir) = bundled_font_dir(&root_list, &exe_dir) {
				setup_bundled_font(config, None, &font_dir);
			}
			return;
		}
	};
	if let Some(font_dir) = bundled_font_dir(&root_list, &exe_dir) {
		setup_bundled_font(config, Some(&root), &font_dir);
	}
	let set_if_unset = |name: &str, value: &std::path::Path| {
		if std::env::var_os(name).is_none() && value.exists() {
			std::env::set_var(name, value);
		}
	};
	set_if_unset(
		"GSETTINGS_SCHEMA_DIR",
		&root.join("share").join("glib-2.0").join("schemas"),
	);
	set_if_unset("GTK_PATH", &root.join("lib").join("gtk-4.0"));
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
	//loaders.cacheはモジュールの絶対パスを持つため、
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
	//フェーズ:SQL読み込み、Vulkan初期化、アセット読み込み、データ取得、認証、サーバー接続
	let (splash, splash_progress) = splash_window();
	splash.present();
	//表示が確定してから中央へ寄せる(早すぎるとWMに上書きされる)
	{
		let splash_weak = splash.downgrade();
		glib::timeout_add_local(Duration::from_millis(100), move || {
			if let Some(splash) = splash_weak.upgrade() {
				center_splash(&splash);
			}
			glib::ControlFlow::Break
		});
	}
	splash_progress.set(0, "データベースを開く", 0, 2, "rumichat.db", 0.0, "SQL読み込み");
	//スプラッシュが出た直後は2秒ほど待つ(wait中は進捗バーを出さない)
	{
		let deadline = std::time::Instant::now() + Duration::from_secs(2);
		while std::time::Instant::now() < deadline {
			glib::MainContext::default().iteration(true);
		}
	}
	splash_progress.progress_box.set_visible(true);
	splash_progress.center.set_visible(true);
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
	//アプリ内SQLiteは設定ディレクトリに置く
	//(Linux ~/.config/rumichat、macOS Library/Application Support/rumichat、
	//Windows %APPDATA%\rumichat)
	splash_progress.set(0, "マイグレーション", 1, 2, "rumichat.db", 0.0, "SQL読み込み");
	let db = std::sync::Arc::new(
		db::Db::open(&config.config_dir.join("rumichat.db"))
			.or_else(|| db::Db::open(std::path::Path::new(":memory:")))
			.expect("SQLiteを開けない"),
	);
	splash_progress.set(1, "描画初期化", 0, 1, "GTK", 0.0, "Vulkan初期化");
	splash_progress.set(2, "フォント登録", 0, 1, "UDEV Gothic", 0.0, "アセット読み込み");
	//絵文字データは毎回取得し、画像は未キャッシュ分だけ取得する
	{
		splash_progress.set(3, "絵文字データ", 0, 2, "emoji.rumiserver.jp", 0.0, "データ取得");
		pump_main_context();
		let (progress_sender, progress_receiver) =
			channel::<(String, usize, usize)>();
		std::thread::spawn(move || {
			emoji::startup_fetch(|label, done, total| {
				let _ = progress_sender.send((label.to_string(), done, total));
			});
		});
		loop {
			match progress_receiver.try_recv() {
				Ok((label, done, total)) => {
					let ratio = if total == 0 {
						1.0
					} else {
						done as f64 / total as f64
					};
					//タスクは絵文字データ→絵文字画像の2つ。
					//プログレスは今のタスクの件数進捗
					let task_done = if label == "絵文字画像" { 1 } else { 0 };
					splash_progress.set(
						3,
						&label,
						task_done,
						2,
						&format!("{}/{}", done, total),
						ratio,
						"データ取得",
					);
					glib::MainContext::default().iteration(true);
				}
				Err(std::sync::mpsc::TryRecvError::Empty) => {
					glib::MainContext::default().iteration(true);
				}
				Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
			}
		}
	}
	//TPM無し警告(初回のみ)
	if net::tpm_device().is_none()
		&& db.setting_get("no_tpm_warned").is_none()
		&& config.config_dir.join("NO_TPM").exists() == false
	{
			let dialog = gtk::MessageDialog::new(
				None::<&gtk::Window>,
				gtk::DialogFlags::MODAL,
				gtk::MessageType::Warning,
				gtk::ButtonsType::Ok,
				"TPMがないので機密情報が平文で保存されます",
			);
			run_dialog(&dialog);
			dialog.destroy();
		db.setting_set("no_tpm_warned", "1");
	}
	if db.token_get().is_none()
		&& config.config_dir.join("TOKEN").exists() == false
	{
		//RuAuth
		let wait_window = gtk::Window::new();
		wait_window.set_title(Some("認証"));
		wait_window.set_child(Some(&gtk::Label::new(Some(
			"ブラウザで認証を承認してください…",
		))));
		wait_window.present();
		pump_main_context();
		match net::ruauth(&config) {
			Ok((seed, fingerprint)) => {
				if net::token_save(&db, &config, &seed) == false {
					startup_dialog("TOKENの保存に失敗しました", None);
					return;
				}
				db.setting_set("fingerprint", &fingerprint);
				restart_self();
			}
			Err(detail) => {
				wait_window.destroy();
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
	splash_progress.set(4, "トークン読み込み", 0, 1, "TOKEN", 0.0, "認証");
	let seed = match net::token_load(&db, &config) {
		Some(seed) => seed,
		None => {
			if startup_dialog(
				"エラーが発生しました。\n▼詳細\nTOKENを読み込めませんでした",
				Some("再認証する"),
			) {
				db.token_delete();
				let _ = std::fs::remove_file(config.config_dir.join("TOKEN"));
				let _ = std::fs::remove_file(config.config_dir.join("FINGERPRINT"));
				restart_self();
			}
			return;
		}
	};
	let fingerprint = match db.setting_get("fingerprint") {
		Some(text) if text.trim().is_empty() == false => text.trim().to_string(),
		_ => {
			//旧FINGERPRINTファイルからは移行して消す
			match std::fs::read_to_string(config.config_dir.join("FINGERPRINT")) {
				Ok(text) if text.trim().is_empty() == false => {
					let text = text.trim().to_string();
					db.setting_set("fingerprint", &text);
					let _ = std::fs::remove_file(config.config_dir.join("FINGERPRINT"));
					text
				}
				_ => {
					eprintln!("FINGERPRINTがありません");
					return;
				}
			}
		}
	};
	let auth = Auth { seed, fingerprint };

	//待機表示しつつ認証確認とストリーミング接続
	splash_progress.set(5, "認証確認と接続", 0, 1, "ストリーミング", 0.0, "サーバー接続");
	pump_main_context();
	//デバッグ用:スプラッシュを数秒見せる(メインコンテキストを回すのでGIFも回る)
	{
		let deadline = std::time::Instant::now() + Duration::from_secs(3);
		while std::time::Instant::now() < deadline {
			glib::MainContext::default().iteration(true);
		}
	}
	//認証確認とストリーミング接続は別スレッドで行い、待つ間メインコンテキストを回して
	//スプラッシュのGIFが止まらないようにする
	let (connect_sender, connect_receiver) = channel();
	{
		let config = config.clone();
		let auth = auth.clone();
		std::thread::spawn(move || {
			let result = net::signed_api(&auth, &config.account_url, "GET", "/api/session/self", None)
				.map_err(|detail| (true, detail))
				.and_then(|self_root| {
					net::stream_first_connect(&config, &auth)
						.map(|first_stream| (self_root, first_stream))
						.map_err(|detail| (false, detail))
				});
			let _ = connect_sender.send(result);
		});
	}
	let connect_result = loop {
		match connect_receiver.try_recv() {
			Ok(result) => break result,
			Err(std::sync::mpsc::TryRecvError::Empty) => {
				glib::MainContext::default().iteration(true);
			}
			Err(std::sync::mpsc::TryRecvError::Disconnected) => {
				break Err((false, "接続スレッドが終了しました".to_string()));
			}
		}
	};
	let (self_root, first_stream) = match connect_result {
		Ok(pair) => pair,
		Err((is_auth, detail)) => {
			splash.destroy();
			let message = if is_auth {
				format!(
					"アカウントの認証確認に失敗しました。TOKENが無効な可能性があります\n▼詳細\n{}",
					detail
				)
			} else {
				format!("エラーが発生しました。\n▼詳細\n{}", detail)
			};
			if startup_dialog(&message, Some("再試行")) {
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
	splash_progress.set(6, "完了", 1, 1, "完了", 1.0, "完了");
	splash.destroy();

	build_ui_and_run(config, db, auth, self_user_id, self_display_name, first_stream);
}

//瑠海式進捗バー:フェーズ(ブロック、現在は点滅・完了は常時点灯)、
//タスク(終わったタスク/全タスク)、プログレス(今のタスクの進捗)
struct SplashProgress {
	center: gtk::Box,
	progress_box: gtk::Box,
	phase_block_list: Vec<gtk::Box>,
	task_bar: gtk::ProgressBar,
	task_label: gtk::Label,
	progress_bar: gtk::ProgressBar,
	progress_label: gtk::Label,
	label: gtk::Label,
	current_phase: std::cell::Cell<usize>,
}
impl SplashProgress {
	#[allow(clippy::too_many_arguments)]
	//タスクバーはフェーズ内の完了タスク数/全タスク数、
	//プログレスバーは今のタスクの進捗
	fn set(
		&self,
		phase: usize,
		task_name: &str,
		task_done: usize,
		task_total: usize,
		progress_name: &str,
		progress: f64,
		text: &str,
	) {
		let task = if task_total == 0 {
			1.0
		} else {
			task_done as f64 / task_total as f64
		};
		self.current_phase.set(phase);
		for (index, block) in self.phase_block_list.iter().enumerate() {
			//点滅で暗くなったまま次のフェーズへ進まないよう戻す
			block.set_opacity(1.0);
			block.remove_css_class("splash-phase-done");
			block.remove_css_class("splash-phase-current");
			if index < phase {
				block.add_css_class("splash-phase-done");
			} else if index == phase {
				block.add_css_class("splash-phase-current");
			}
		}
		self.task_bar.set_fraction(task.clamp(0.0, 1.0));
		self.task_label.set_text(&format!(
			"{} ({}/{})",
			task_name, task_done, task_total
		));
		self.progress_bar.set_fraction(progress.clamp(0.0, 1.0));
		self.progress_label.set_text(&format!(
			"{} {}%",
			progress_name,
			(progress.clamp(0.0, 1.0) * 100.0) as i32
		));
		self.label.set_text(text);
		self.label.queue_resize();
		if let Some(parent) = self.label.parent() {
			parent.queue_resize();
		}
		pump_main_context();
	}
}

//起動時のスプラッシュ画面。背景はsplash画像、中央にloading.gifと文言、
//下に瑠海式進捗バー。ウィンドウ自体は透過させ、後ろと合成される
fn splash_window() -> (gtk::Window, std::rc::Rc<SplashProgress>) {
	let window = gtk::Window::new();
	window.set_title(Some("チャットクライアント"));
	window.set_default_size(512, 256);
	window.set_resizable(false);
	window.set_decorated(false);
	window.add_css_class("splash-window");
	let css = gtk::CssProvider::new();
	css.load_from_data(
		".splash-window { background: transparent; } \
		 .splash-text { color: #fff; font-size: 14pt; font-weight: bold; } \
		 .splash-phase { background: #fff; border-radius: 3px; min-height: 10px; } \
		 .splash-phase-done { background: #FED6E3; } \
		 .splash-phase-current { background: #FED6E3; } \
		 .splash-bar trough { background: #fff; border-radius: 3px; min-height: 8px; } \
		 .splash-bar progress { background: #FED6E3; border-radius: 3px; } \
		 .splash-bar-label { color: #fff; font-size: 9pt; } \
		 .splash-version { color: #EC407A; font-size: 11pt; font-weight: bold; }",
	);
	if let Some(display) = gdk::Display::default() {
		gtk::style_context_add_provider_for_display(
			&display,
			&css,
			gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 2,
		);
	}
	let overlay = gtk::Overlay::new();
	let background_loader = gdk_pixbuf::PixbufLoader::new();
	let _ = background_loader.write(include_bytes!("../asset/splash/supulash.png"));
	let _ = background_loader.close();
	if let Some(pixbuf) = background_loader.pixbuf() {
		let background = gtk::Picture::for_pixbuf(&pixbuf);
		background.set_content_fit(gtk::ContentFit::Cover);
		overlay.set_child(Some(&background));
	}
	let center = gtk::Box::new(gtk::Orientation::Horizontal, 12);
	center.set_halign(gtk::Align::Center);
	center.set_valign(gtk::Align::Center);
	let loading = gtk::Picture::new();
	loading.set_size_request(28, 28);
	loading.set_can_shrink(true);
	loading.set_hexpand(false);
	loading.set_vexpand(false);
	loading.set_halign(gtk::Align::Center);
	loading.set_valign(gtk::Align::Center);
	loading.set_content_fit(gtk::ContentFit::Contain);
	let gif_loader = gdk_pixbuf::PixbufLoader::new();
	let _ = gif_loader.write(include_bytes!("../asset/splash/loading.gif"));
	let _ = gif_loader.close();
	if let Some(animation) = gif_loader.animation() {
		let iter = animation.iter(Some(std::time::SystemTime::now()));
		if let Some(frame) = iter.pixbuf().scale_simple(
			28,
			28,
			gdk_pixbuf::InterpType::Bilinear,
		) {
			loading.set_pixbuf(Some(&frame));
		}
		let loading_weak = loading.downgrade();
		glib::timeout_add_local(Duration::from_millis(50), move || {
			let Some(loading) = loading_weak.upgrade() else {
				return glib::ControlFlow::Break;
			};
			iter.advance(std::time::SystemTime::now());
			if let Some(frame) = iter.pixbuf().scale_simple(
				28,
				28,
				gdk_pixbuf::InterpType::Bilinear,
			) {
				loading.set_pixbuf(Some(&frame));
			}
			glib::ControlFlow::Continue
		});
	}
	center.append(&loading);
	let label = gtk::Label::new(Some("データ取得"));
	label.add_css_class("splash-text");
	center.append(&label);
	overlay.add_overlay(&center);
	//右上のメッセージアイコンのところにバージョン
	let version_label = gtk::Label::new(Some(concat!("v", env!("CARGO_PKG_VERSION"))));
	version_label.add_css_class("splash-version");
	version_label.set_halign(gtk::Align::End);
	version_label.set_valign(gtk::Align::Start);
	version_label.set_margin_top(28);
	version_label.set_margin_end(36);
	overlay.add_overlay(&version_label);
	//下に瑠海式進捗バー
	let progress_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
	progress_box.set_valign(gtk::Align::End);
	progress_box.set_margin_start(16);
	progress_box.set_margin_end(16);
	progress_box.set_margin_bottom(16);
	let phase_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
	let mut phase_block_list = Vec::new();
	for _ in 0..6 {
		let block = gtk::Box::new(gtk::Orientation::Horizontal, 0);
		block.add_css_class("splash-phase");
		block.set_hexpand(true);
		phase_box.append(&block);
		phase_block_list.push(block);
	}
	progress_box.append(&phase_box);
	let task_label = gtk::Label::new(None);
	task_label.add_css_class("splash-bar-label");
	task_label.set_halign(gtk::Align::Start);
	progress_box.append(&task_label);
	let task_bar = gtk::ProgressBar::new();
	task_bar.add_css_class("splash-bar");
	progress_box.append(&task_bar);
	let progress_label = gtk::Label::new(None);
	progress_label.add_css_class("splash-bar-label");
	progress_label.set_halign(gtk::Align::Start);
	progress_box.append(&progress_label);
	let progress_bar = gtk::ProgressBar::new();
	progress_bar.add_css_class("splash-bar");
	progress_box.append(&progress_bar);
	overlay.add_overlay(&progress_box);
	window.set_child(Some(&overlay));
	progress_box.set_visible(false);
	center.set_visible(false);
	let progress = std::rc::Rc::new(SplashProgress {
		center,
		progress_box,
		phase_block_list,
		task_bar,
		task_label,
		progress_bar,
		progress_label,
		label,
		current_phase: std::cell::Cell::new(0),
	});
	//現在フェーズの点滅
	{
		let progress_weak = std::rc::Rc::downgrade(&progress);
		let mut lit = true;
		glib::timeout_add_local(Duration::from_millis(400), move || {
			let Some(progress) = progress_weak.upgrade() else {
				return glib::ControlFlow::Break;
			};
			lit = !lit;
			if let Some(block) = progress
				.phase_block_list
				.get(progress.current_phase.get())
			{
				block.set_opacity(if lit { 1.0 } else { 0.35 });
			}
			glib::ControlFlow::Continue
		});
	}
	(window, progress)
}

//スプラッシュを画面中央へ寄せる。GTK4に位置指定APIが無いので
//プラットフォーム固有の方法でやる。不明なOS・環境では何もしない
fn center_splash(window: &gtk::Window) {
	#[cfg(target_os = "windows")]
	center_splash_windows(window);
	#[cfg(target_os = "macos")]
	center_splash_macos(window);
	#[cfg(target_os = "linux")]
	center_splash_linux(window);
	let _ = window;
}

#[cfg(target_os = "windows")]
fn center_splash_windows(window: &gtk::Window) {
	#[link(name = "user32")]
	extern "system" {
		fn gdk_win32_surface_get_handle(surface: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
		fn GetSystemMetrics(index: i32) -> i32;
		fn SetWindowPos(
			hwnd: *mut std::ffi::c_void,
			insert_after: *mut std::ffi::c_void,
			x: i32,
			y: i32,
			cx: i32,
			cy: i32,
			flags: u32,
		) -> i32;
	}
	let Some(surface) = window.surface() else { return };
	unsafe {
		let hwnd = gdk_win32_surface_get_handle(surface.as_ptr() as *mut _);
		if hwnd.is_null() == false {
			let screen_width = GetSystemMetrics(0);
			let screen_height = GetSystemMetrics(1);
			SetWindowPos(
				hwnd,
				std::ptr::null_mut(),
				(screen_width - 512) / 2,
				(screen_height - 256) / 2,
				0,
				0,
				0x0001 | 0x0004,
			);
		}
	}
}

#[cfg(target_os = "macos")]
fn center_splash_macos(window: &gtk::Window) {
	#[link(name = "objc")]
	extern "C" {
		fn g_object_get(object: *mut std::ffi::c_void, first_property_name: *const u8, ...);
		fn objc_msgSend(receiver: *mut std::ffi::c_void, selector: *mut std::ffi::c_void, ...) -> *mut std::ffi::c_void;
		fn sel_registerName(name: *const u8) -> *mut std::ffi::c_void;
	}
	let Some(surface) = window.surface() else { return };
	unsafe {
		//GdkMacosSurfaceの"native"プロパティがNSWindow*。
		//公開のgetter関数は無い(gdk_macos_surface_get_native_windowは存在しない)
		let mut native: *mut std::ffi::c_void = std::ptr::null_mut();
		g_object_get(
			surface.as_ptr() as *mut _,
			b"native\0".as_ptr(),
			&mut native as *mut *mut std::ffi::c_void,
			std::ptr::null::<u8>(),
		);
		if native.is_null() == false {
			//NSWindow center
			objc_msgSend(native, sel_registerName(b"center\0".as_ptr()));
		}
	}
}

#[cfg(target_os = "linux")]
fn center_splash_linux(window: &gtk::Window) {
	let backend = gdk::Display::default()
		.map(|display| display.type_().name().to_string())
		.unwrap_or_default();
	eprintln!("splash center backend={}", backend);
	if backend.contains("Wayland") {
		//Waylandはアプリから位置を指定できない。
		//対応コンポジタでは外部コマンドで中央へ寄せる
		let title = "チャットクライアント";
		let _ = std::process::Command::new("swaymsg")
			.args([format!("[title=\"{}\"] move position center", title)])
			.output();
		let _ = std::process::Command::new("hyprctl")
			.args(["dispatch", "centerwindow"])
			.output();
		return;
	}
	if std::env::var_os("DISPLAY").is_none() {
		return;
	}
	#[link(name = "X11")]
	extern "C" {
		fn gdk_x11_surface_get_xid(surface: *mut std::ffi::c_void) -> u64;
		fn XOpenDisplay(name: *const u8) -> *mut std::ffi::c_void;
		fn XDefaultScreen(display: *mut std::ffi::c_void) -> i32;
		fn XDisplayWidth(display: *mut std::ffi::c_void, screen: i32) -> i32;
		fn XDisplayHeight(display: *mut std::ffi::c_void, screen: i32) -> i32;
		fn XMoveWindow(display: *mut std::ffi::c_void, window: u64, x: i32, y: i32) -> i32;
		fn XFlush(display: *mut std::ffi::c_void) -> i32;
		fn XCloseDisplay(display: *mut std::ffi::c_void) -> i32;
	}
	let Some(surface) = window.surface() else { return };
	unsafe {
		let xid = gdk_x11_surface_get_xid(surface.as_ptr() as *mut _);
		let display = XOpenDisplay(std::ptr::null());
		if display.is_null() == false && xid != 0 {
			//全ディスプレイ合計ではなく、プライマリ(先頭)モニタの中央へ
			let geometry = gdk::Display::default()
				.and_then(|display| display.monitors().item(0))
				.and_downcast::<gdk::Monitor>()
				.map(|monitor| monitor.geometry());
			let (origin_x, origin_y, width, height) = match geometry {
				Some(rect) => (rect.x(), rect.y(), rect.width(), rect.height()),
				None => {
					let screen = XDefaultScreen(display);
					(
						0,
						0,
						XDisplayWidth(display, screen),
						XDisplayHeight(display, screen),
					)
				}
			};
			eprintln!(
				"splash center xid={} monitor={}x{}+{}+{}",
				xid, width, height, origin_x, origin_y
			);
			XMoveWindow(
				display,
				xid,
				origin_x + (width - 512) / 2,
				origin_y + (height - 256) / 2,
			);
			XFlush(display);
			XCloseDisplay(display);
		}
	}
}

fn build_ui_and_run(
	config: Config,
	db: std::sync::Arc<db::Db>,
	auth: Auth,
	self_user_id: i64,
	self_display_name: String,
	first_stream: net::StreamKind,
) {
	//テーマに依らないアプリ固有の骨格CSS。テーマ(AuroraGlass・外部テーマ)は
	//APPLICATION優先度で当てるので、その一段下に置いて色や形はテーマに譲る。
	//これが無いとシステムテーマ時に添付タイルや選択中カードの枠まで消える。
	//メンション背景色mention_bgはここが既定値で、テーマ側の@define-colorで差し替えられる
	let css = gtk::CssProvider::new();
	css.load_from_data(
		"\
		@define-color mention_bg rgba(254, 214, 227, 0.45);\n\
		.plate { background-color: @theme_base_color; border: 1px solid alpha(currentColor, 0.18); border-radius: 5px; }\n\
		#group-icon, #group-icon-selected { padding: 0; border-radius: 999px; font-weight: bold; }\n\
		#group-icon { border: 2px solid transparent; }\n\
		#group-icon-selected { border: 2px solid currentColor; }\n\
		#chat-title { font-weight: bold; font-size: 14pt; }\n\
		#left-header { border-bottom: 1px solid alpha(currentColor, 0.18); }\n\
		#left-list row:selected label { font-weight: bold; }\n\
		#message-row-editing { background: alpha(currentColor, 0.12); border-radius: 5px; }\n\
		.message-mentioned { background-color: @mention_bg; color: #222; border-radius: 5px; }\n\
		#entry-scroll { border: 1px solid alpha(currentColor, 0.35); border-radius: 6px; }\n\
		#entry-placeholder { opacity: 0.55; }\n\
		#pending-file-tile, #pending-file-tile-image { border: 1px solid alpha(currentColor, 0.35); border-radius: 8px; padding: 4px; }\n\
		#pending-file-name { font-size: 9pt; opacity: 0.7; }\n\
		#pending-file-name-row { background: alpha(currentColor, 0.08); border-radius: 4px; padding: 0 3px; }\n\
		#pending-file-name-row-on-image { background: rgba(255,255,255,0.75); color: #222; border-radius: 4px; padding: 0 3px; }\n\
		#pending-file-name-row button, #pending-file-name-row-on-image button { padding: 0 2px; min-width: 0; min-height: 0; }\n\
		#pending-file-preview-text { font-family: monospace; font-size: 7pt; background-color: #fff; color: #222; border-radius: 4px; padding: 4px; }\n\
		#video-play-mark { font-size: 28pt; color: white; text-shadow: 0 0 6px black; }\n\
		#theme-card-selected { border: 2px solid currentColor; }\n\
		paned > separator { background: transparent; border: none; box-shadow: none; min-width: 0px; min-height: 8px; }\n",
	);
	if let Some(display) = gdk::Display::default() {
		gtk::style_context_add_provider_for_display(
			&display,
			&css,
			gtk::STYLE_PROVIDER_PRIORITY_APPLICATION - 1,
		);
	}

	let window = gtk::Window::new();
	window.set_widget_name("main-window");
	window.set_title(Some("チャットクライアント"));
	window.set_default_size(1100, 700);
	//GTK4にはウィンドウアイコンのAPIが無いため、アイコン名だけ伝える
	gtk::Window::set_default_icon_name("rumichat");
	let main_loop = glib::MainLoop::new(None, false);
	let loop_clone = main_loop.clone();
	window.connect_close_request(move |_| {
		loop_clone.quit();
		glib::Propagation::Proceed
	});

	let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
	window.set_child(Some(&vbox));

	//上バー
	let top_bar = plate::Plate::new(gtk::Orientation::Horizontal, 0);
	top_bar.set_widget_name("group-bar");
	let bar_scroll = gtk::ScrolledWindow::new();
	bar_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
	let group_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
	group_bar.set_margin_start(10);
	group_bar.set_margin_end(10);
	group_bar.set_margin_top(10);
	group_bar.set_margin_bottom(10);
	bar_scroll.set_child(Some(&group_bar));
	add_vertical_wheel_to_horizontal_scroll(&bar_scroll);
	pack_start(top_bar.upcast_ref::<gtk::Box>(), &bar_scroll, true, true, 0);
	pack_start(top_bar.upcast_ref::<gtk::Box>(), 
		&gtk::Separator::new(gtk::Orientation::Vertical),
		false,
		false,
		4,
	);
	let self_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
	let self_icon = gtk::Image::new();
	let self_name = gtk::Label::new(Some(&self_display_name));
	let settings_button = gtk::Button::with_label("⚙");
	pack_start(&self_box, &self_icon, false, false, 0);
	pack_start(&self_box, &self_name, false, false, 0);
	pack_start(&self_box, &settings_button, false, false, 0);
	self_box.set_margin_end(10);
	pack_start(top_bar.upcast_ref::<gtk::Box>(), &self_box, false, false, 0);
	top_bar.set_margin_start(10);
	top_bar.set_margin_end(10);
	top_bar.set_margin_top(10);
	top_bar.set_margin_bottom(5);
	pack_start(&vbox, &top_bar, false, false, 0);

	//下:左一覧+右ペイン
	let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
	paned.set_position(280);
	pack_start(&vbox, &paned, true, true, 0);

	let left_box = plate::Plate::new(gtk::Orientation::Vertical, 0);
	let left_header_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
	left_header_box.set_widget_name("left-header");
	//ホームでボタンが消えても縦幅が変わらないよう固定する
	left_header_box.set_size_request(-1, 40);
	let left_header = gtk::Label::new(Some("ホーム"));
	left_header.set_halign(gtk::Align::Start);
	left_header.set_ellipsize(pango::EllipsizeMode::End);
	left_header.set_margin_start(10);
	let left_menu_button = gtk::Button::with_label("☰");
	left_menu_button.set_tooltip_text(Some("グループメニュー"));
	left_menu_button.set_valign(gtk::Align::Center);
	pack_start(&left_header_box, &left_header, true, true, 0);
	pack_start(&left_header_box, &left_menu_button, false, false, 0);
	pack_start(left_box.upcast_ref::<gtk::Box>(), &left_header_box, false, false, 0);
	let left_scroll = gtk::ScrolledWindow::new();
	left_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
	let left_list = gtk::ListBox::new();
	left_list.set_widget_name("left-list");
	left_scroll.set_child(Some(&left_list));
	pack_start(left_box.upcast_ref::<gtk::Box>(), &left_scroll, true, true, 0);
	left_box.set_margin_start(10);
	left_box.set_margin_end(5);
	left_box.set_margin_top(5);
	left_box.set_margin_bottom(10);
	paned.set_start_child(Some(&left_box));
	paned.set_resize_start_child(false);
	paned.set_shrink_start_child(false);

	let right_stack = gtk::Stack::new();
	//ホームペイン(DMを開く)
	let home_pane = gtk::Box::new(gtk::Orientation::Vertical, 12);
	let home_dm_label = gtk::Label::new(Some("DMを開く"));
	let home_dm_hint = gtk::Label::new(Some("相手のユーザーIDを入力してください"));
	let home_dm_hbox = gtk::Box::new(gtk::Orientation::Horizontal, 4);
	let home_dm_entry = gtk::Entry::new();
	let home_dm_button = gtk::Button::with_label("DMを開く");
	pack_start(&home_dm_hbox, &home_dm_entry, true, true, 0);
	pack_start(&home_dm_hbox, &home_dm_button, false, false, 0);
	home_dm_hbox.set_margin_start(24);
	home_dm_hbox.set_margin_end(24);
	pack_start(&home_pane, &home_dm_label, false, false, 0);
	pack_start(&home_pane, &home_dm_hint, false, false, 0);
	pack_start(&home_pane, &home_dm_hbox, false, false, 0);
	home_pane.set_valign(gtk::Align::Center);
	//ホーム画面もPLATEに載せる
	let home_plate = plate::Plate::new(gtk::Orientation::Vertical, 0);
	home_plate.set_margin_start(5);
	home_plate.set_margin_end(10);
	home_plate.set_margin_top(5);
	home_plate.set_margin_bottom(10);
	home_pane.set_vexpand(true);
	pack_start(
		home_plate.upcast_ref::<gtk::Box>(),
		&home_pane,
		true,
		true,
		0,
	);
	right_stack.add_named(&home_plate, Some("home"));
	//空ペインもPLATEにする
	let empty_plate = plate::Plate::new(gtk::Orientation::Vertical, 0);
	empty_plate.set_margin_start(5);
	empty_plate.set_margin_end(10);
	empty_plate.set_margin_top(5);
	empty_plate.set_margin_bottom(10);
	right_stack.add_named(&empty_plate, Some("empty"));
	//チャットペイン
	let chat_pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
	let chat_header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
	//左ヘッダーと縦幅を揃える。メンバーアイコンの有無でも変わらない
	chat_header.set_size_request(-1, 40);
	let chat_title = gtk::Label::new(Some(""));
	chat_title.set_widget_name("chat-title");
	chat_title.set_halign(gtk::Align::Start);
	chat_title.set_valign(gtk::Align::Center);
	chat_title.set_ellipsize(pango::EllipsizeMode::End);
	chat_title.set_max_width_chars(24);
	chat_title.set_margin_start(10);
	pack_start(&chat_header, &chat_title, false, false, 0);
	//グループ部屋のときだけ部屋名の横にメンバーアイコンを並べる。
	//人数が多いときは横スクロールで見る
	let member_icon_scroll =
		gtk::ScrolledWindow::new();
	member_icon_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
	member_icon_scroll.set_valign(gtk::Align::Center);
	let member_icon_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
	member_icon_box.set_margin_top(4);
	member_icon_box.set_margin_bottom(4);
	member_icon_box.set_margin_end(10);
	member_icon_scroll.set_child(Some(&member_icon_box));
	add_vertical_wheel_to_horizontal_scroll(&member_icon_scroll);
	pack_start(&chat_header, &member_icon_scroll, true, true, 0);
	let chat_plate = plate::Plate::new(gtk::Orientation::Vertical, 0);
	chat_plate.set_margin_start(5);
	chat_plate.set_margin_end(10);
	chat_plate.set_margin_top(5);
	chat_plate.set_margin_bottom(5);
	pack_start(chat_plate.upcast_ref::<gtk::Box>(), &chat_header, false, false, 0);
	pack_start(chat_plate.upcast_ref::<gtk::Box>(),
		&gtk::Separator::new(gtk::Orientation::Horizontal),
		false,
		false,
		0,
	);
	let msg_scroll = gtk::ScrolledWindow::new();
	msg_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
	let msg_list = gtk::ListBox::new();
	msg_list.set_selection_mode(gtk::SelectionMode::None);
	msg_scroll.set_child(Some(&msg_list));
	//上にスクロールしている間だけ右下に出る「一番下へ戻る」ボタン
	let msg_overlay = gtk::Overlay::new();
	msg_overlay.set_child(Some(&msg_scroll));
	let scroll_bottom_button = gtk::Button::with_label("↓ 一番下へ戻る");
	scroll_bottom_button.set_halign(gtk::Align::End);
	scroll_bottom_button.set_valign(gtk::Align::End);
	scroll_bottom_button.set_margin_end(16);
	scroll_bottom_button.set_margin_bottom(16);
	scroll_bottom_button.set_visible(false);
	msg_overlay.add_overlay(&scroll_bottom_button);
	pack_start(chat_plate.upcast_ref::<gtk::Box>(), &msg_overlay, true, true, 0);
	pack_start(&chat_pane, &chat_plate, true, true, 0);
	let entry_hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
	entry_hbox.set_margin_start(10);
	entry_hbox.set_margin_end(10);
	entry_hbox.set_margin_top(10);
	entry_hbox.set_margin_bottom(10);
	let plus_button = gtk::Button::with_label("+");
	//メイン入力欄はTextView。macOSのGTK4 quartz IMは確定時に
	//commitがpreedit_changedより先に出るため、GtkText(Entry)経路だと
	//古いカーソル位置でPangoのassertionが出る。TextViewはその経路を通らない。
	//複数行入力・ペーストもそのまま許容する
	let entry = gtk::TextView::new();
	entry.set_wrap_mode(gtk::WrapMode::WordChar);
	entry.set_left_margin(6);
	entry.set_right_margin(6);
	entry.set_top_margin(4);
	entry.set_bottom_margin(4);
	entry.set_accepts_tab(false);
	let entry_placeholder = gtk::Label::new(Some("メッセージを入力…"));
	entry_placeholder.set_widget_name("entry-placeholder");
	entry_placeholder.set_halign(gtk::Align::Start);
	entry_placeholder.set_valign(gtk::Align::Start);
	entry_placeholder.set_margin_start(8);
	entry_placeholder.set_margin_top(5);
	entry_placeholder.set_can_target(false);
	let entry_overlay = gtk::Overlay::new();
	entry_overlay.set_child(Some(&entry));
	entry_overlay.add_overlay(&entry_placeholder);
	let entry_scroll = gtk::ScrolledWindow::new();
	entry_scroll.set_widget_name("entry-scroll");
	entry_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
	entry_scroll.set_min_content_height(32);
	//通常は1行、Shift+Enterの改行で最大4行まで広がり、それ以上はスクロール
	entry_scroll.set_max_content_height(92);
	entry_scroll.set_propagate_natural_height(true);
	entry_scroll.set_child(Some(&entry_overlay));
	let send_button = gtk::Button::with_label("送信");
	send_button.set_valign(gtk::Align::End);
	plus_button.set_valign(gtk::Align::End);
	let emoji_button = gtk::Button::with_label("😀");
	emoji_button.set_tooltip_text(Some("絵文字ピッカー"));
	emoji_button.set_valign(gtk::Align::End);
	pack_start(&entry_hbox, &plus_button, false, false, 0);
	pack_start(&entry_hbox, &emoji_button, false, false, 0);
	pack_start(&entry_hbox, &entry_scroll, true, true, 0);
	pack_start(&entry_hbox, &send_button, false, false, 0);
	//送信待ちの添付ファイル表示バー(入力欄の上)
	let pending_file_box = gtk::Grid::new();
	pending_file_box.set_column_spacing(8);
	pending_file_box.set_valign(gtk::Align::Start);
	pending_file_box.set_margin_start(10);
	pending_file_box.set_margin_end(10);
	pending_file_box.set_margin_top(10);
	pending_file_box.set_margin_bottom(2);
	let pending_file_bar = gtk::ScrolledWindow::new();
	pending_file_bar.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
	pending_file_bar.set_child(Some(&pending_file_box));
	add_vertical_wheel_to_horizontal_scroll(&pending_file_bar);
	pending_file_bar.set_visible(false);
	let entry_plate = plate::Plate::new(gtk::Orientation::Vertical, 0);
	entry_plate.set_margin_start(5);
	entry_plate.set_margin_end(10);
	entry_plate.set_margin_top(5);
	entry_plate.set_margin_bottom(10);
	pack_start(entry_plate.upcast_ref::<gtk::Box>(), &pending_file_bar, false, false, 0);
	pack_start(entry_plate.upcast_ref::<gtk::Box>(), &entry_hbox, false, false, 0);
	pack_start(&chat_pane, &entry_plate, false, false, 0);
	right_stack.add_named(&chat_pane, Some("chat"));
	right_stack.set_visible_child_name("home");
	paned.set_end_child(Some(&right_stack));
	paned.set_resize_end_child(true);
	paned.set_shrink_end_child(false);

	let (job_sender, job_receiver) = channel::<Job>();
	let (stream_sender, stream_receiver) = channel::<StreamMessage>();

	db.log("info", "起動");
	let app: SharedApp = Rc::new(RefCell::new(App {
		db: db.clone(),
		settings: Settings::load(&db, &config.config_dir),
		font_family: db
			.setting_get("font_family")
			.unwrap_or_else(|| "UDEV Gothic".to_string()),
		font_css: gtk::CssProvider::new(),
		theme_name: db
			.setting_get("theme")
			.unwrap_or_else(|| "AuroraGlass".to_string()),
		theme_css: gtk::CssProvider::new(),
		group_icon_shape: db
			.setting_get("group_icon_shape")
			.unwrap_or_else(|| "circle".to_string()),
		group_icon_css: gtk::CssProvider::new(),
		background_css: gtk::CssProvider::new(),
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
		entry_preedit_active: Rc::new(Cell::new(false)),
		send_button: send_button.clone(),
		pending_file_list: Vec::new(),
		pending_file_bar: pending_file_bar.clone(),
		pending_file_box: pending_file_box.clone(),
		file_image_cache: HashMap::new(),
		file_texture_cache: HashMap::new(),
		file_animation_cache: HashMap::new(),
		file_image_fetching: HashSet::new(),
		file_head_cache: HashMap::new(),
		file_head_fetching: HashSet::new(),
		emoji_image_fetching: HashSet::new(),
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
		group_unread_room_map: HashMap::new(),
		room_group_map: HashMap::new(),
		ack_last_sent: None,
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
		pending_scroll_anchor: Rc::new(RefCell::new(None)),
		scroll_anchor_generation: 0,
		restore_scroll: None,
		inserting_from_cache: false,
		scroll_save_last: std::time::Instant::now(),
		stick_to_bottom: Rc::new(Cell::new(true)),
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
	let press_controller = gtk::EventControllerLegacy::new();
	press_controller.connect_event(move |_, event| {
		if event.event_type() == gdk::EventType::ButtonPress {
			if let Ok(borrowed) = app_clear_selection.try_borrow() {
				let (x, y) = event.position().unwrap_or((0.0, 0.0));
				let press = (event.time(), x as i32, y as i32);
				if borrowed.selection_label_press.get() != press {
					for row in &borrowed.rows {
						for label in [&row.separator, &row.head] {
							clear_label_selection(label);
						}
						let buffer = row.body.buffer();
						buffer.place_cursor(&buffer.start_iter());
					}
				}
			}
		}
		glib::Propagation::Proceed
	});
	window.add_controller(press_controller);
	let app_send = app.clone();
	send_button.connect_clicked(move |_| on_send(&app_send));
	let app_key = app.clone();
	let key_controller = gtk::EventControllerKey::new();
	//TextView自身のキー処理より先に拾う(Enter送信・上矢印編集・Escキャンセル用)。
	//IME変換中かどうかはpreedit-changedで追跡し、変換中は素通しする
	key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
	key_controller.connect_key_pressed(move |_, key, _, state| {
		on_entry_key_press(&app_key, key, state)
	});
	entry.add_controller(key_controller);
	let entry_preedit_active = app.borrow().entry_preedit_active.clone();
	let entry_placeholder_preedit = entry_placeholder.clone();
	let entry_buffer_preedit = entry.buffer();
	entry.connect_preedit_changed(move |_, preedit| {
		entry_preedit_active.set(preedit.is_empty() == false);
		//プリエディット表示とプレースホルダが重ならないようにする
		entry_placeholder_preedit
			.set_visible(preedit.is_empty() && entry_buffer_preedit.char_count() == 0);
	});
	//プレースホルダは本文が空のときだけ出す
	let entry_placeholder_clone = entry_placeholder.clone();
	entry.buffer().connect_changed(move |buffer| {
		entry_placeholder_clone.set_visible(buffer.char_count() == 0);
	});
	let app_plus = app.clone();
	plus_button.connect_clicked(move |button| show_entry_plus_menu(&app_plus, button));
	let app_emoji = app.clone();
	{
		let app_emoji = app_emoji.clone();
		let emoji_button = emoji_button.clone();
		emoji_button.connect_clicked(move |button| {
			show_emoji_picker(&app_emoji, button)
		});
	}
	//初回オープンも速くするため、暇なときに先に作っておく
	{
		let app_prewarm = app.clone();
		let button_prewarm = emoji_button.clone();
		glib::idle_add_local_once(move || {
			let _ = build_emoji_picker(&app_prewarm, &button_prewarm);
		});
	}
	//入力されたUnicode絵文字を:名前:へ変換する(IME変換中は触らない)
	{
		let converting = Rc::new(Cell::new(false));
		let preedit_active = app.borrow().entry_preedit_active.clone();
		entry.buffer().connect_changed(move |buffer| {
			if converting.get() || preedit_active.get() {
				return;
			}
			let text = buffer
				.text(&buffer.start_iter(), &buffer.end_iter(), false)
				.to_string();
			let converted = emoji::convert_unicode_to_name(&text);
			if converted == text {
				return;
			}
			let cursor_offset = buffer
				.iter_at_mark(&buffer.get_insert())
				.offset()
				.max(0) as usize;
			let prefix: String = text.chars().take(cursor_offset).collect();
			let new_cursor =
				emoji::convert_unicode_to_name(&prefix).chars().count() as i32;
			converting.set(true);
			buffer.set_text(&converted);
			buffer.place_cursor(&buffer.iter_at_offset(new_cursor));
			converting.set(false);
		});
	}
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
		//size-allocateが無いため、vadjustmentのupper変化(changed)で拾う
		let stick_to_bottom = app.borrow().stick_to_bottom.clone();
		let app_stick = app.clone();
		let adjustment = msg_scroll.vadjustment();
		adjustment.connect_changed(move |adjustment| {
			if stick_to_bottom.get()
				&& app_stick.borrow().inserting_older == false
			{
				//一番下に張り付いている間は、画像読み込み等で
				//アイテムの高さが変わっても下端へ寄せ直す
				let adjustment = adjustment.clone();
				glib::idle_add_local_once(move || {
					adjustment.set_value(adjustment.upper() - adjustment.page_size());
				});
			}
		});
	}
	{
		let app_bottom = app.clone();
		scroll_bottom_button.connect_clicked(move |_| {
			app_bottom.borrow().stick_to_bottom.set(true);
			scroll_to_bottom(&app_bottom);
		});
	}
	//上端近くで過去履歴を読む
	let app_scroll = app.clone();
	{ let adjustment = msg_scroll.vadjustment();
		let stick_to_bottom = app.borrow().stick_to_bottom.clone();
		let button = scroll_bottom_button.clone();
		let last_value = Rc::new(Cell::new(0.0f64));
		let last_upper = Rc::new(Cell::new(0.0f64));
		adjustment.connect_value_changed(move |adjustment| {
			let value = adjustment.value();
			let upper = adjustment.upper();
			//絵文字等の読み込みで全体の高さが増えただけなら、
			//下端から離れた扱いにしない(張り付きを維持する)
			let grew_only = stick_to_bottom.get()
				&& upper > last_upper.get()
				&& value >= last_value.get() - 1.0;
			last_value.set(value);
			last_upper.set(upper);
			let near_bottom = grew_only
				|| value + adjustment.page_size() >= upper - 80.0;
			stick_to_bottom.set(near_bottom);
			if grew_only {
				let adjustment = adjustment.clone();
				glib::idle_add_local_once(move || {
					adjustment
						.set_value(adjustment.upper() - adjustment.page_size());
				});
			}
			button.set_visible(near_bottom == false);
			//一番下へ戻ったら、遡り中に溜まった未読を既読にする
			if near_bottom {
				let ack_room_id = match app_scroll.try_borrow() {
					Ok(borrowed) => match borrowed.current_room_id {
						Some(room_id)
							if borrowed.unread.get(&room_id).copied().unwrap_or(0) > 0 =>
						{
							Some(room_id)
						}
						_ => None,
					},
					Err(_) => None,
				};
				if let Some(room_id) = ack_room_id {
					let app_ack = app_scroll.clone();
					glib::idle_add_local_once(move || {
						post_room_ack(&app_ack, room_id);
						app_ack.borrow().rebuild_left_list();
					});
				}
			}
			//どこまで遡っているかを記録する(500ms間引き)。
			//一番下へ戻ったら記録を消す。復元途中は記録しない
			{
				//borrow保持中に発火した場合は記録を諦める(panic回避)
				let mut borrowed = match app_scroll.try_borrow_mut() {
					Ok(borrowed) => borrowed,
					Err(_) => return,
				};
				if borrowed.restore_scroll.is_none()
					&& borrowed.scroll_save_last.elapsed()
						>= std::time::Duration::from_millis(500)
				{
					if let Some(room_id) = borrowed.current_room_id {
						borrowed.scroll_save_last = std::time::Instant::now();
						if near_bottom {
							borrowed.db.history_scroll_delete(room_id);
						} else {
							let value = adjustment.value();
							let msg_list = borrowed.msg_list.clone();
							let anchor = borrowed.rows.iter().find_map(|row| {
								if row.dummy_token != 0 {
									return None;
								}
								let (_, y) = row
									.row
									.translate_coordinates(&msg_list, 0.0, 0.0)?;
								let height = row.row.height() as f64;
								if y + height > value {
									Some((row.message_id, (y - value) as i64))
								} else {
									None
								}
							});
							if let Some((message_id, offset)) = anchor {
								borrowed
									.db
									.history_scroll_set(room_id, message_id, offset);
							}
						}
					}
				}
			}
			//一番上まで来てからではなく、1画面分手前で先読みする
			if adjustment.value() < adjustment.page_size() {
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
						set_selectable_label_text(&row.head, &head);
					}
				}
			}
		}
		glib::ControlFlow::Continue
	});

	//ジョブ・ストリームのポーリング
	//モーダル表示中はrun_dialogの入れ子ループでこのタイマーが発火する。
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
	{
		let font_family = app.borrow().font_family.clone();
		apply_font(&app, &font_family);
		let theme_name = app.borrow().theme_name.clone();
		apply_theme(&app, &theme_name);
		let group_icon_shape = app.borrow().group_icon_shape.clone();
		apply_group_icon_shape(&app, &group_icon_shape);
		apply_background(&app);
	}
	window.present();
	app.borrow().rebuild_member_icons();
	app.borrow().rebuild_left_list();
	main_loop.run();
	//終了時に貼り付け画像だけ抹消する(添付キャッシュは次回も使う)
	let _ = std::fs::remove_dir_all(net::cache_dir().join("paste"));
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
	fn settings_parse_and_serialize() {
		assert_eq!(Settings::parse(""), Settings::default());
		assert_eq!(
			Settings::parse("send_key=ctrl_enter\nnewline_key=enter\n"),
			Settings {
				send_key: SendKey::CtrlEnter,
				newline_key: NewlineKey::Enter,
			}
		);
		//未知のキー・値は既定値のまま
		assert_eq!(
			Settings::parse("unknown=1\nsend_key=bogus\n"),
			Settings::default()
		);
		//競合した保存内容は送信優先で改行が既定へ戻る
		assert_eq!(
			Settings::parse("send_key=enter\nnewline_key=enter\n"),
			Settings::default()
		);
		let settings = Settings {
			send_key: SendKey::CtrlEnter,
			newline_key: NewlineKey::CtrlEnter,
		};
		assert_eq!(
			Settings::parse(&settings.serialize()).send_key,
			SendKey::CtrlEnter
		);
		let settings = Settings {
			send_key: SendKey::Enter,
			newline_key: NewlineKey::CtrlEnter,
		};
		assert_eq!(Settings::parse(&settings.serialize()), settings);
	}

	#[test]
	fn settings_conflict_resolution() {
		//送信を改行と競合させると改行がShift+Enterへずれる
		let settings = Settings {
			send_key: SendKey::Enter,
			newline_key: NewlineKey::CtrlEnter,
		}
		.with_send_key(SendKey::CtrlEnter);
		assert_eq!(settings.newline_key, NewlineKey::ShiftEnter);
		//改行を送信と競合させると送信がもう一方へずれる
		let settings = Settings::default().with_newline_key(NewlineKey::Enter);
		assert_eq!(settings.send_key, SendKey::CtrlEnter);
		assert_eq!(settings.newline_key, NewlineKey::Enter);
		let settings = settings.with_newline_key(NewlineKey::CtrlEnter);
		assert_eq!(settings.send_key, SendKey::Enter);
		assert_eq!(settings.newline_key, NewlineKey::CtrlEnter);
		//競合しない変更はもう片方を動かさない
		let settings = Settings::default().with_send_key(SendKey::CtrlEnter);
		assert_eq!(settings.newline_key, NewlineKey::ShiftEnter);
	}

	#[test]
	fn entry_key_action_assignment() {
		//既定:Enter送信、Shift+Enter改行、Ctrl+Enterは素通し
		let settings = Settings::default();
		assert_eq!(
			entry_key_action(settings, false, false),
			EntryKeyAction::Send
		);
		assert_eq!(
			entry_key_action(settings, true, false),
			EntryKeyAction::Newline
		);
		assert_eq!(
			entry_key_action(settings, false, true),
			EntryKeyAction::Proceed
		);
		assert_eq!(
			entry_key_action(settings, true, true),
			EntryKeyAction::Proceed
		);
		//Ctrl+Enter送信、Enter改行
		let settings = Settings {
			send_key: SendKey::CtrlEnter,
			newline_key: NewlineKey::Enter,
		};
		assert_eq!(
			entry_key_action(settings, false, true),
			EntryKeyAction::Send
		);
		assert_eq!(
			entry_key_action(settings, false, false),
			EntryKeyAction::Newline
		);
		//Enter送信、Ctrl+Enter改行
		let settings = Settings {
			send_key: SendKey::Enter,
			newline_key: NewlineKey::CtrlEnter,
		};
		assert_eq!(
			entry_key_action(settings, false, true),
			EntryKeyAction::Newline
		);
	}

	#[test]
	fn default_icon_has_opaque_pixels() {
		let pixbuf = make_default_icon(2, "相手ユーザー", 32);
		assert_eq!(pixbuf.width(), 32);
		assert_eq!(pixbuf.height(), 32);
		let pixels = unsafe { pixbuf.pixels() };
		//中心付近は円の内側で不透明なはず
		let center = ((16 * 32 + 16) * 4) as usize;
		assert_eq!(pixels[center + 3], 255, "center pixel: {:?}", &pixels[center..center + 4]);
		//四隅は円の外で透明なはず
		assert_eq!(pixels[3], 0);
	}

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
	fn mention_id_list_parse() {
		let message = net::dict_of(vec![(
			"MENTION_LIST",
			Value::Array(vec![Value::I64(100), Value::I64(999), Value::I64(100)]),
		)]);
		assert_eq!(parse_mention_id_list(&message), Some(vec![100, 999]));
		//空配列は空一覧
		let message = net::dict_of(vec![("MENTION_LIST", Value::Array(vec![]))]);
		assert_eq!(parse_mention_id_list(&message), Some(Vec::new()));
		//古いサーバーで欠けている場合はNone(落とさない)
		let message = net::dict_of(vec![("TEXT", Value::String("hi".to_string()))]);
		assert_eq!(parse_mention_id_list(&message), None);
	}

	#[test]
	fn ack_list_parse() {
		let root = net::dict_of(vec![(
			"LIST",
			Value::Array(vec![
				net::dict_of(vec![
					("ROOM_ID", Value::I64(100)),
					("UNREAD_COUNT", Value::I64(3)),
					("MENTION_UNREAD_COUNT", Value::I64(1)),
				]),
				//件数が欠けていても0として読む
				net::dict_of(vec![("ROOM_ID", Value::I64(200))]),
				//ROOM_IDが無いものは捨てる
				net::dict_of(vec![("UNREAD_COUNT", Value::I64(9))]),
			]),
		)]);
		let list = parse_ack_list(&root);
		assert_eq!(list.len(), 2);
		assert_eq!(list[0].room_id, 100);
		assert_eq!(list[0].unread_count, 3);
		assert_eq!(list[0].mention_unread_count, 1);
		assert_eq!(list[1].room_id, 200);
		assert_eq!(list[1].unread_count, 0);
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

	#[test]
	fn binary_viewer_streams_text_and_hex_with_limit() {
		let dir = std::env::temp_dir().join(format!(
			"rumichat-binary-viewer-test-{}",
			std::process::id()
		));
		let _ = std::fs::create_dir_all(&dir);

		//テキストはそのまま、上限を超えたら先頭だけ+案内
		let text_path = dir.join("text.txt");
		std::fs::write(&text_path, "あいうえおかきくけこ").unwrap();
		let (sender, receiver) = channel::<String>();
		stream_binary_viewer(&text_path, 12, 4, sender);
		let shown: String = receiver.iter().collect();
		assert!(shown.starts_with("あいうえ"));
		assert!(shown.contains("先頭12Bだけ表示"));

		//バイナリは16進ダンプ、上限を超えたら先頭だけ+案内
		let bin_path = dir.join("bin.dat");
		std::fs::write(&bin_path, [0x00u8, 0x01, 0xAB, 0xFF, 0x10, 0x20]).unwrap();
		let (sender, receiver) = channel::<String>();
		stream_binary_viewer(&bin_path, 1024, 4, sender);
		let shown: String = receiver.iter().collect();
		assert!(shown.starts_with("00000000  00 01 AB FF"));
		assert!(shown.contains("先頭4Bだけ表示"));

		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn full_image_decode_reads_to_end() {
		//256KiBの読み込み単位を超える静止画でも、最後まで
		//デコードされること(途中から灰色一色になるバグの回帰テスト)
		let width = 800i32;
		let height = 800i32;
		let mut data = vec![0u8; (width * height * 3) as usize];
		let mut seed = 0x12345678u32;
		for byte in data.iter_mut() {
			seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
			*byte = (seed >> 24) as u8;
		}
		let source = gdk_pixbuf::Pixbuf::from_bytes(
			&glib::Bytes::from(&data),
			gdk_pixbuf::Colorspace::Rgb,
			false,
			8,
			width,
			height,
			width * 3,
		);
		let path = std::env::temp_dir().join(format!(
			"rumichat-full-image-test-{}.png",
			std::process::id()
		));
		source.savev(&path, "png", &[]).unwrap();
		assert!(std::fs::metadata(&path).unwrap().len() > 256 * 1024);
		let (pixbuf, is_gif) = decode_full_image_file(&path).unwrap();
		assert_eq!(is_gif, false);
		assert_eq!(pixbuf.width(), width);
		assert_eq!(pixbuf.height(), height);
		//右下の画素まで元の色と一致すること
		let pixels = pixbuf.read_pixel_bytes();
		let offset = ((height - 1) * pixbuf.rowstride() + (width - 1) * 3) as usize;
		let expected = ((height - 1) * width * 3 + (width - 1) * 3) as usize;
		assert_eq!(&pixels[offset..offset + 3], &data[expected..expected + 3]);
		let _ = std::fs::remove_file(&path);
	}

}
