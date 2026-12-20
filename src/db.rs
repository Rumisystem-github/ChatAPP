//アプリ内SQLite。設定・ログ・キャッシュ情報を記録する。
//METAテーブルにDBバージョンを持ち、マイグレーションで育てる
use libsqlite3_sys as ffi;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct Db {
	handle: Mutex<*mut ffi::sqlite3>,
}

//Mutexで直列化するのでスレッド間共有してよい
unsafe impl Send for Db {}
unsafe impl Sync for Db {}

const DB_VERSION: i64 = 4;

//マイグレーション。添字+1がその版数になる
const MIGRATION_LIST: &[&str] = &[
	//V1
	"CREATE TABLE SETTING (NAME TEXT NOT NULL PRIMARY KEY, VALUE TEXT NOT NULL);
	 CREATE TABLE LOG (ID INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT, CREATE_AT INTEGER NOT NULL, LEVEL TEXT NOT NULL, MESSAGE TEXT NOT NULL);
	 CREATE TABLE CACHE_FILE (FILE_ID INTEGER NOT NULL PRIMARY KEY, MIMETYPE TEXT NOT NULL, PATH TEXT NOT NULL, SIZE INTEGER NOT NULL, CREATE_AT INTEGER NOT NULL);
	 CREATE TABLE CACHE_THUMB (FILE_ID INTEGER NOT NULL PRIMARY KEY, PATH TEXT NOT NULL, SIZE INTEGER NOT NULL, CREATE_AT INTEGER NOT NULL);",
	//V2: トークン(TPM封印済み、または平文の種)
	"CREATE TABLE TOKEN (ID INTEGER NOT NULL PRIMARY KEY, DATA BLOB NOT NULL);",
	//V3: グループごとに最後に開いていた部屋と、ホームで最後に開いていたDM
	"CREATE TABLE HISTORY_GROUP (GROUP_ID INTEGER NOT NULL PRIMARY KEY, ROOM_ID INTEGER NOT NULL);
	 CREATE TABLE HISTORY_DM (ID INTEGER NOT NULL PRIMARY KEY, ROOM_ID INTEGER NOT NULL);",
	//V4: 部屋ごとにどこまで遡っていたか(先頭に見えていたメッセージとずれ)
	"CREATE TABLE HISTORY_SCROLL (ROOM_ID INTEGER NOT NULL PRIMARY KEY, MESSAGE_ID INTEGER NOT NULL, OFFSET INTEGER NOT NULL);",
];

fn now_sec() -> i64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|duration| duration.as_secs() as i64)
		.unwrap_or(0)
}

impl Db {
	pub fn open(path: &Path) -> Option<Db> {
		if let Some(dir) = path.parent() {
			let _ = std::fs::create_dir_all(dir);
		}
		let path_c = CString::new(path.to_string_lossy().as_bytes()).ok()?;
		let mut handle: *mut ffi::sqlite3 = std::ptr::null_mut();
		let result = unsafe {
			ffi::sqlite3_open_v2(
				path_c.as_ptr(),
				&mut handle,
				ffi::SQLITE_OPEN_READWRITE
					| ffi::SQLITE_OPEN_CREATE
					| ffi::SQLITE_OPEN_FULLMUTEX,
				std::ptr::null(),
			)
		};
		if result != ffi::SQLITE_OK || handle.is_null() {
			if handle.is_null() == false {
				unsafe { ffi::sqlite3_close(handle) };
			}
			return None;
		}
		let db = Db {
			handle: Mutex::new(handle),
		};
		if db.migrate() == false {
			return None;
		}
		Some(db)
	}

	fn migrate(&self) -> bool {
		if self.exec(
			"CREATE TABLE IF NOT EXISTS META (NAME TEXT NOT NULL PRIMARY KEY, VALUE TEXT NOT NULL)",
			&[],
		) == false
		{
			return false;
		}
		let mut version: i64 = self
			.query_one(
				"SELECT VALUE FROM META WHERE NAME = 'DB_VERSION'",
				&[],
			)
			.and_then(|value| value.parse().ok())
			.unwrap_or(0);
		while version < DB_VERSION {
			let sql = MIGRATION_LIST[version as usize];
			if self.exec("BEGIN", &[]) == false {
				return false;
			}
			let ok = self.exec(sql, &[])
				&& self.exec(
					"INSERT INTO META (NAME, VALUE) VALUES ('DB_VERSION', ?1) \
					 ON CONFLICT(NAME) DO UPDATE SET VALUE = excluded.VALUE",
					&[Value::Text((version + 1).to_string())],
				);
			if ok == false || self.exec("COMMIT", &[]) == false {
				let _ = self.exec("ROLLBACK", &[]);
				return false;
			}
			version += 1;
		}
		true
	}

	//---------- 設定(SETTING: NAME/VALUEを下に伸ばす) ----------
	pub fn setting_get(&self, name: &str) -> Option<String> {
		self.query_one(
			"SELECT VALUE FROM SETTING WHERE NAME = ?1",
			&[Value::Text(name.to_string())],
		)
	}

	pub fn setting_set(&self, name: &str, value: &str) -> bool {
		self.exec(
			"INSERT INTO SETTING (NAME, VALUE) VALUES (?1, ?2) \
			 ON CONFLICT(NAME) DO UPDATE SET VALUE = excluded.VALUE",
			&[
				Value::Text(name.to_string()),
				Value::Text(value.to_string()),
			],
		)
	}

	//---------- ログ ----------
	pub fn log(&self, level: &str, message: &str) {
		let _ = self.exec(
			"INSERT INTO LOG (CREATE_AT, LEVEL, MESSAGE) VALUES (?1, ?2, ?3)",
			&[
				Value::Int(now_sec()),
				Value::Text(level.to_string()),
				Value::Text(message.to_string()),
			],
		);
	}

	//---------- キャッシュ情報(存在検知はSQL経由) ----------
	pub fn cache_file_path(&self, file_id: i64) -> Option<PathBuf> {
		let path = self.query_one(
			"SELECT PATH FROM CACHE_FILE WHERE FILE_ID = ?1",
			&[Value::Int(file_id)],
		)?;
		let path = PathBuf::from(path);
		//実ファイルが消えていたら記録も消して無し扱い
		match std::fs::metadata(&path) {
			Ok(metadata) if metadata.len() > 0 => Some(path),
			_ => {
				let _ = self.exec(
					"DELETE FROM CACHE_FILE WHERE FILE_ID = ?1",
					&[Value::Int(file_id)],
				);
				None
			}
		}
	}

	pub fn cache_file_record(&self, file_id: i64, mimetype: &str, path: &Path) {
		let size = std::fs::metadata(path).map(|m| m.len() as i64).unwrap_or(0);
		let _ = self.exec(
			"INSERT INTO CACHE_FILE (FILE_ID, MIMETYPE, PATH, SIZE, CREATE_AT) \
			 VALUES (?1, ?2, ?3, ?4, ?5) \
			 ON CONFLICT(FILE_ID) DO UPDATE SET MIMETYPE = excluded.MIMETYPE, \
			 PATH = excluded.PATH, SIZE = excluded.SIZE, CREATE_AT = excluded.CREATE_AT",
			&[
				Value::Int(file_id),
				Value::Text(mimetype.to_string()),
				Value::Text(path.to_string_lossy().to_string()),
				Value::Int(size),
				Value::Int(now_sec()),
			],
		);
	}

	pub fn cache_thumb_path(&self, file_id: i64) -> Option<PathBuf> {
		let path = self.query_one(
			"SELECT PATH FROM CACHE_THUMB WHERE FILE_ID = ?1",
			&[Value::Int(file_id)],
		)?;
		let path = PathBuf::from(path);
		match std::fs::metadata(&path) {
			Ok(metadata) if metadata.len() > 0 => Some(path),
			_ => {
				let _ = self.exec(
					"DELETE FROM CACHE_THUMB WHERE FILE_ID = ?1",
					&[Value::Int(file_id)],
				);
				None
			}
		}
	}

	pub fn cache_thumb_record(&self, file_id: i64, path: &Path) {
		let size = std::fs::metadata(path).map(|m| m.len() as i64).unwrap_or(0);
		let _ = self.exec(
			"INSERT INTO CACHE_THUMB (FILE_ID, PATH, SIZE, CREATE_AT) \
			 VALUES (?1, ?2, ?3, ?4) \
			 ON CONFLICT(FILE_ID) DO UPDATE SET PATH = excluded.PATH, \
			 SIZE = excluded.SIZE, CREATE_AT = excluded.CREATE_AT",
			&[
				Value::Int(file_id),
				Value::Text(path.to_string_lossy().to_string()),
				Value::Int(size),
				Value::Int(now_sec()),
			],
		);
	}

	pub fn cache_clear_record(&self) {
		let _ = self.exec("DELETE FROM CACHE_FILE", &[]);
		let _ = self.exec("DELETE FROM CACHE_THUMB", &[]);
	}

	//---------- トークン ----------
	pub fn token_get(&self) -> Option<Vec<u8>> {
		self.query_blob("SELECT DATA FROM TOKEN WHERE ID = 1", &[])
	}

	pub fn token_set(&self, data: &[u8]) -> bool {
		self.exec(
			"INSERT INTO TOKEN (ID, DATA) VALUES (1, ?1) \
			 ON CONFLICT(ID) DO UPDATE SET DATA = excluded.DATA",
			&[Value::Blob(data.to_vec())],
		)
	}

	pub fn token_delete(&self) {
		let _ = self.exec("DELETE FROM TOKEN WHERE ID = 1", &[]);
	}

	//---------- 最後に開いていた部屋 ----------
	pub fn history_group_get(&self, group_id: i64) -> Option<i64> {
		self.query_one(
			"SELECT ROOM_ID FROM HISTORY_GROUP WHERE GROUP_ID = ?1",
			&[Value::Int(group_id)],
		)
		.and_then(|value| value.parse().ok())
	}

	pub fn history_dm_get(&self) -> Option<i64> {
		self.query_one("SELECT ROOM_ID FROM HISTORY_DM WHERE ID = 1", &[])
			.and_then(|value| value.parse().ok())
	}

	pub fn history_dm_set(&self, room_id: i64) {
		let _ = self.exec(
			"INSERT INTO HISTORY_DM (ID, ROOM_ID) VALUES (1, ?1) \
			 ON CONFLICT(ID) DO UPDATE SET ROOM_ID = excluded.ROOM_ID",
			&[Value::Int(room_id)],
		);
	}

	pub fn history_group_set(&self, group_id: i64, room_id: i64) {
		let _ = self.exec(
			"INSERT INTO HISTORY_GROUP (GROUP_ID, ROOM_ID) VALUES (?1, ?2) \
			 ON CONFLICT(GROUP_ID) DO UPDATE SET ROOM_ID = excluded.ROOM_ID",
			&[Value::Int(group_id), Value::Int(room_id)],
		);
	}

	pub fn history_scroll_get(&self, room_id: i64) -> Option<(i64, i64)> {
		let message_id = self
			.query_one(
				"SELECT MESSAGE_ID FROM HISTORY_SCROLL WHERE ROOM_ID = ?1",
				&[Value::Int(room_id)],
			)?
			.parse()
			.ok()?;
		let offset = self
			.query_one(
				"SELECT OFFSET FROM HISTORY_SCROLL WHERE ROOM_ID = ?1",
				&[Value::Int(room_id)],
			)?
			.parse()
			.ok()?;
		Some((message_id, offset))
	}

	pub fn history_scroll_set(&self, room_id: i64, message_id: i64, offset: i64) {
		let _ = self.exec(
			"INSERT INTO HISTORY_SCROLL (ROOM_ID, MESSAGE_ID, OFFSET) \
			 VALUES (?1, ?2, ?3) \
			 ON CONFLICT(ROOM_ID) DO UPDATE SET MESSAGE_ID = excluded.MESSAGE_ID, \
			 OFFSET = excluded.OFFSET",
			&[Value::Int(room_id), Value::Int(message_id), Value::Int(offset)],
		);
	}

	pub fn history_scroll_delete(&self, room_id: i64) {
		let _ = self.exec(
			"DELETE FROM HISTORY_SCROLL WHERE ROOM_ID = ?1",
			&[Value::Int(room_id)],
		);
	}

	//---------- 低レベル ----------
	fn exec(&self, sql: &str, param_list: &[Value]) -> bool {
		self.run(sql, param_list, false).is_some()
	}

	fn query_one(&self, sql: &str, param_list: &[Value]) -> Option<String> {
		self.run(sql, param_list, true)?
	}

	fn query_blob(&self, sql: &str, param_list: &[Value]) -> Option<Vec<u8>> {
		let _ = param_list;
		let handle = *self.handle.lock().ok()?;
		unsafe {
			let sql_c = CString::new(sql).ok()?;
			let mut stmt: *mut ffi::sqlite3_stmt = std::ptr::null_mut();
			if ffi::sqlite3_prepare_v2(
				handle,
				sql_c.as_ptr(),
				-1,
				&mut stmt,
				std::ptr::null_mut(),
			) != ffi::SQLITE_OK
			{
				return None;
			}
			let result = if ffi::sqlite3_step(stmt) == ffi::SQLITE_ROW {
				let data = ffi::sqlite3_column_blob(stmt, 0);
				let len = ffi::sqlite3_column_bytes(stmt, 0);
				if data.is_null() || len < 0 {
					None
				} else {
					Some(
						std::slice::from_raw_parts(data as *const u8, len as usize)
							.to_vec(),
					)
				}
			} else {
				None
			};
			ffi::sqlite3_finalize(stmt);
			result
		}
	}

	fn run(
		&self,
		sql: &str,
		param_list: &[Value],
		want_row: bool,
	) -> Option<Option<String>> {
		let handle = *self.handle.lock().ok()?;
		unsafe {
			let sql_c = CString::new(sql).ok()?;
			let mut rest = sql_c.as_ptr();
			let mut result = None;
			//複文SQL(マイグレーション)を順に実行する
			loop {
				let mut stmt: *mut ffi::sqlite3_stmt = std::ptr::null_mut();
				let mut tail: *const std::ffi::c_char = std::ptr::null();
				let prepared = ffi::sqlite3_prepare_v2(
					handle,
					rest,
					-1,
					&mut stmt,
					&mut tail,
				);
				if prepared != ffi::SQLITE_OK {
					return None;
				}
				if stmt.is_null() {
					break;
				}
				for (index, value) in param_list.iter().enumerate() {
					let position = (index + 1) as i32;
					match value {
						Value::Int(number) => {
							ffi::sqlite3_bind_int64(stmt, position, *number);
						}
						Value::Text(text) => {
							ffi::sqlite3_bind_text(
								stmt,
								position,
								text.as_ptr() as *const std::ffi::c_char,
								text.len() as i32,
								ffi::SQLITE_TRANSIENT(),
							);
						}
						Value::Blob(data) => {
							ffi::sqlite3_bind_blob(
								stmt,
								position,
								data.as_ptr() as *const std::ffi::c_void,
								data.len() as i32,
								ffi::SQLITE_TRANSIENT(),
							);
						}
					}
				}
				loop {
					let stepped = ffi::sqlite3_step(stmt);
					if stepped == ffi::SQLITE_ROW {
						if want_row && result.is_none() {
							let text = ffi::sqlite3_column_text(stmt, 0);
							if text.is_null() == false {
								let bytes = std::ffi::CStr::from_ptr(
									text as *const std::ffi::c_char,
								)
								.to_bytes();
								result =
									Some(String::from_utf8_lossy(bytes).to_string());
							}
						}
						continue;
					}
					if stepped != ffi::SQLITE_DONE {
						ffi::sqlite3_finalize(stmt);
						return None;
					}
					break;
				}
				ffi::sqlite3_finalize(stmt);
				if tail.is_null() || *tail == 0 {
					break;
				}
				rest = tail;
			}
			Some(result)
		}
	}
}

impl Drop for Db {
	fn drop(&mut self) {
		if let Ok(handle) = self.handle.lock() {
			unsafe { ffi::sqlite3_close(*handle) };
		}
	}
}

enum Value {
	Int(i64),
	Text(String),
	Blob(Vec<u8>),
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn migrate_and_setting() {
		let path = std::env::temp_dir().join(format!(
			"rumichat-db-test-{}.db",
			std::process::id()
		));
		let _ = std::fs::remove_file(&path);
		{
			let db = Db::open(&path).unwrap();
			assert_eq!(
				db.query_one("SELECT VALUE FROM META WHERE NAME = 'DB_VERSION'", &[]),
				Some("4".to_string())
			);
			assert!(db.setting_set("send_key", "enter"));
			assert_eq!(db.setting_get("send_key"), Some("enter".to_string()));
			assert!(db.setting_set("send_key", "ctrl_enter"));
			assert_eq!(db.setting_get("send_key"), Some("ctrl_enter".to_string()));
			db.log("info", "test");
			db.cache_file_record(42, "image/png", &path);
			assert_eq!(db.cache_file_path(42), Some(path.clone()));
			db.cache_clear_record();
			assert_eq!(db.cache_file_path(42), None);
			assert!(db.token_set(&[1, 2, 3]));
			assert_eq!(db.token_get(), Some(vec![1, 2, 3]));
			db.history_dm_set(100);
			db.history_group_set(5, 200);
			db.history_group_set(5, 201);
			assert_eq!(db.history_dm_get(), Some(100));
			assert_eq!(db.history_group_get(5), Some(201));
			assert_eq!(db.history_group_get(9), None);
			db.history_scroll_set(7, 123, -4);
			assert_eq!(db.history_scroll_get(7), Some((123, -4)));
			db.history_scroll_delete(7);
			assert_eq!(db.history_scroll_get(7), None);
		}
		//再オープンでマイグレーションが二重に走らない
		let db = Db::open(&path).unwrap();
		assert_eq!(db.setting_get("send_key"), Some("ctrl_enter".to_string()));
		drop(db);
		let _ = std::fs::remove_file(&path);
	}
}
