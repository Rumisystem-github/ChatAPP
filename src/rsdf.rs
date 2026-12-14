//RSDFのRust実装(C版rsdf.c・Java版RSDFEncoder/RSDFDecoderとバイト互換)
//形式: マジック"RSDF\0" + ルート要素(辞書0x00か配列0x01のみ)
//型タグ: 辞書0x00、配列0x01、文字列0x02、真偽値0x03、i8 0x04、i16 0x05、i32 0x06、i64 0x07、バイナリ0x10、null 0xFF
//長さ・件数は全てi32ビッグエンディアン。文字列と辞書キーは長さ前置きのUTF-8
//i8とi16はエンコードでは出さず、デコード時にJava版・C版に合わせて符号なしで読みI32として返す
//真偽値のバイトは0x01のときだけtrueで、それ以外はfalse(C版と同じ)
//辞書の重複キーはデコード時に後勝ちで上書きし、位置は最初の出現位置を保つ(C版のrsdf_dict_setと同じ)
//文字列・キーがUTF-8として壊れている場合はエラー(C版は素通しするが、RustのStringでは保持できないため)
//文字列・キー中のNUL文字はそのまま保持する(C版は再エンコード時にNULで切り捨てる)
//外部crate依存なし。rustc 1.85以降のAPIは使わない

const MAGIC_NUMBER: [u8; 5] = [b'R', b'S', b'D', b'F', 0x00];
const MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
	Null,
	Dict(Vec<(String, Value)>),
	Array(Vec<Value>),
	String(String),
	Bool(bool),
	I32(i32),
	I64(i64),
	Binary(Vec<u8>),
}

impl Value {
	//辞書から値を取得する。辞書でない場合とキーが無い場合はNone
	pub fn get(&self, key: &str) -> Option<&Value> {
		if let Value::Dict(entry_list) = self {
			for entry in entry_list.iter() {
				if entry.0 == key {
					return Some(&entry.1);
				}
			}
		}
		None
	}

	//辞書へ値を入れる。既存キーは上書きする。辞書でない場合はfalseで、valueは捨てられる
	pub fn set(&mut self, key: &str, value: Value) -> bool {
		if let Value::Dict(entry_list) = self {
			for entry in entry_list.iter_mut() {
				if entry.0 == key {
					entry.1 = value;
					return true;
				}
			}
			entry_list.push((key.to_string(), value));
			return true;
		}
		false
	}

	//配列へ値を追加する。配列でない場合はfalseで、valueは捨てられる
	pub fn push(&mut self, value: Value) -> bool {
		if let Value::Array(item_list) = self {
			item_list.push(value);
			return true;
		}
		false
	}

	//I32とI64のどちらでもi64として返す。それ以外の型はNone
	pub fn as_i64(&self) -> Option<i64> {
		match self {
			Value::I32(value) => Some(*value as i64),
			Value::I64(value) => Some(*value),
			_ => None,
		}
	}

	pub fn as_str(&self) -> Option<&str> {
		if let Value::String(value) = self {
			return Some(value);
		}
		None
	}

	pub fn as_array(&self) -> Option<&[Value]> {
		if let Value::Array(item_list) = self {
			return Some(item_list);
		}
		None
	}

	pub fn as_dict(&self) -> Option<&[(String, Value)]> {
		if let Value::Dict(entry_list) = self {
			return Some(entry_list);
		}
		None
	}

	pub fn as_bool(&self) -> Option<bool> {
		if let Value::Bool(value) = self {
			return Some(*value);
		}
		None
	}

	pub fn as_binary(&self) -> Option<&[u8]> {
		if let Value::Binary(data) = self {
			return Some(data);
		}
		None
	}

	pub fn is_null(&self) -> bool {
		match self {
			Value::Null => true,
			_ => false,
		}
	}
}

//エンコードする。ルートは辞書か配列のみ
pub fn encode(root: &Value) -> Result<Vec<u8>, String> {
	match root {
		Value::Dict(_) => {}
		Value::Array(_) => {}
		_ => return Err("ルートは辞書か配列でなければならない".to_string()),
	}
	let mut out: Vec<u8> = Vec::new();
	out.extend_from_slice(&MAGIC_NUMBER);
	encode_value(root, 0, &mut out)?;
	Ok(out)
}

fn encode_value(value: &Value, depth: usize, out: &mut Vec<u8>) -> Result<(), String> {
	if depth > MAX_DEPTH {
		return Err("入れ子が深すぎる".to_string());
	}
	match value {
		Value::Null => {
			out.push(0xFF);
		}
		Value::Dict(entry_list) => {
			out.push(0x00);
			encode_length(entry_list.len(), out)?;
			for entry in entry_list.iter() {
				encode_length(entry.0.len(), out)?;
				out.extend_from_slice(entry.0.as_bytes());
				encode_value(&entry.1, depth + 1, out)?;
			}
		}
		Value::Array(item_list) => {
			out.push(0x01);
			encode_length(item_list.len(), out)?;
			for item in item_list.iter() {
				encode_value(item, depth + 1, out)?;
			}
		}
		Value::String(string) => {
			out.push(0x02);
			encode_length(string.len(), out)?;
			out.extend_from_slice(string.as_bytes());
		}
		Value::Bool(boolean) => {
			out.push(0x03);
			if *boolean {
				out.push(0x01);
			} else {
				out.push(0x00);
			}
		}
		Value::I32(number) => {
			out.push(0x06);
			out.extend_from_slice(&number.to_be_bytes());
		}
		Value::I64(number) => {
			out.push(0x07);
			out.extend_from_slice(&number.to_be_bytes());
		}
		Value::Binary(data) => {
			out.push(0x10);
			encode_length(data.len(), out)?;
			out.extend_from_slice(data);
		}
	}
	Ok(())
}

fn encode_length(length: usize, out: &mut Vec<u8>) -> Result<(), String> {
	if length > i32::MAX as usize {
		return Err("長さがi32の範囲を超えている".to_string());
	}
	out.extend_from_slice(&(length as i32).to_be_bytes());
	Ok(())
}

//デコードする。末尾に余分なバイトがある場合と、データが途中で終わっている場合はエラー
pub fn decode(data: &[u8]) -> Result<Value, String> {
	match decode_stream(data)? {
		Some((value, consumed)) => {
			if consumed == data.len() {
				Ok(value)
			} else {
				Err("末尾に余分なバイトがある".to_string())
			}
		}
		None => Err("データが途中で終わっている".to_string()),
	}
}

//TCPのようにフレームが分割・結合して届く経路用
//Ok(Some((値, 消費バイト数)))のとき残りは次のフレームとして再び渡す
//Ok(None)はデータ不足(続きを待つ)、Errは壊れたデータ(接続を切る)
//壊れた長さがデータ不足に見える場合があるので、呼び出し側でバッファ上限を決めること
pub fn decode_stream(data: &[u8]) -> Result<Option<(Value, usize)>, String> {
	if data.len() == 0 {
		return Ok(None);
	}
	if data.len() < MAGIC_NUMBER.len() {
		//マジックの途中まで一致していればデータ不足、食い違えば壊れている
		if MAGIC_NUMBER.starts_with(data) {
			return Ok(None);
		}
		return Err("マジックナンバーが一致しない".to_string());
	}
	if data[..MAGIC_NUMBER.len()] != MAGIC_NUMBER[..] {
		return Err("マジックナンバーが一致しない".to_string());
	}
	if data.len() == MAGIC_NUMBER.len() {
		return Ok(None);
	}
	let root_type = data[MAGIC_NUMBER.len()];
	if root_type != 0x00 && root_type != 0x01 {
		return Err("ルートは辞書か配列でなければならない".to_string());
	}
	let mut reader = Reader {
		data: data,
		offset: MAGIC_NUMBER.len(),
	};
	match decode_value(&mut reader, 0) {
		Ok(value) => Ok(Some((value, reader.offset))),
		Err(DecodeError::Incomplete) => Ok(None),
		Err(DecodeError::Invalid(message)) => Err(message),
	}
}

enum DecodeError {
	Incomplete,
	Invalid(String),
}

fn invalid(message: &str) -> DecodeError {
	DecodeError::Invalid(message.to_string())
}

struct Reader<'a> {
	data: &'a [u8],
	offset: usize,
}

impl<'a> Reader<'a> {
	fn read_slice(&mut self, length: usize) -> Result<&'a [u8], DecodeError> {
		if length > self.data.len() - self.offset {
			return Err(DecodeError::Incomplete);
		}
		let slice = &self.data[self.offset..self.offset + length];
		self.offset += length;
		Ok(slice)
	}

	fn read_byte(&mut self) -> Result<u8, DecodeError> {
		let slice = self.read_slice(1)?;
		Ok(slice[0])
	}

	fn read_i32(&mut self) -> Result<i32, DecodeError> {
		let slice = self.read_slice(4)?;
		Ok(i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
	}

	fn read_i64(&mut self) -> Result<i64, DecodeError> {
		let slice = self.read_slice(8)?;
		Ok(i64::from_be_bytes([
			slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
		]))
	}

	//長さ・件数を読む。負数はデータ不足ではなく壊れたデータとして扱う(C版と同じ)
	fn read_length(&mut self) -> Result<usize, DecodeError> {
		let length = self.read_i32()?;
		if length < 0 {
			return Err(invalid("長さが負数である"));
		}
		Ok(length as usize)
	}
}

fn decode_value(reader: &mut Reader, depth: usize) -> Result<Value, DecodeError> {
	if depth > MAX_DEPTH {
		return Err(invalid("入れ子が深すぎる"));
	}
	let type_tag = reader.read_byte()?;
	match type_tag {
		0x00 => {
			let count = reader.read_length()?;
			//件数を信用して確保しない。壊れた件数で巨大確保しないため、実データに合わせて伸ばす
			let mut entry_list: Vec<(String, Value)> = Vec::new();
			for _index in 0..count {
				let key_length = reader.read_length()?;
				let key_slice = reader.read_slice(key_length)?;
				let key = match String::from_utf8(key_slice.to_vec()) {
					Ok(key) => key,
					Err(_) => return Err(invalid("辞書キーがUTF-8でない")),
				};
				let mut value = Some(decode_value(reader, depth + 1)?);
				//重複キーは後勝ちで上書きし、位置は最初の出現位置を保つ
				for entry in entry_list.iter_mut() {
					if entry.0 == key {
						entry.1 = value.take().unwrap();
						break;
					}
				}
				if let Some(value) = value {
					entry_list.push((key, value));
				}
			}
			Ok(Value::Dict(entry_list))
		}
		0x01 => {
			let count = reader.read_length()?;
			let mut item_list: Vec<Value> = Vec::new();
			for _index in 0..count {
				let item = decode_value(reader, depth + 1)?;
				item_list.push(item);
			}
			Ok(Value::Array(item_list))
		}
		0x02 => {
			let length = reader.read_length()?;
			let slice = reader.read_slice(length)?;
			match String::from_utf8(slice.to_vec()) {
				Ok(string) => Ok(Value::String(string)),
				Err(_) => Err(invalid("文字列がUTF-8でない")),
			}
		}
		0x03 => {
			let byte = reader.read_byte()?;
			Ok(Value::Bool(byte == 0x01))
		}
		0x04 => {
			//i8(Java版・C版に合わせて符号なしで読む)
			let byte = reader.read_byte()?;
			Ok(Value::I32(byte as i32))
		}
		0x05 => {
			//i16(Java版・C版に合わせて符号なしで読む)
			let slice = reader.read_slice(2)?;
			Ok(Value::I32(((slice[0] as i32) << 8) | (slice[1] as i32)))
		}
		0x06 => Ok(Value::I32(reader.read_i32()?)),
		0x07 => Ok(Value::I64(reader.read_i64()?)),
		0x10 => {
			let length = reader.read_length()?;
			let slice = reader.read_slice(length)?;
			Ok(Value::Binary(slice.to_vec()))
		}
		0xFF => Ok(Value::Null),
		_ => Err(invalid("未知の型タグである")),
	}
}

#[cfg(test)]
mod test {
	use super::*;

	//C版rsdf.cで生成した既知バイト列を16進文字列から戻す
	fn from_hex(hex: &str) -> Vec<u8> {
		let hex_byte_list = hex.as_bytes();
		let mut byte_list: Vec<u8> = Vec::new();
		let mut index = 0;
		while index < hex_byte_list.len() {
			let high = hex_digit(hex_byte_list[index]);
			let low = hex_digit(hex_byte_list[index + 1]);
			byte_list.push((high << 4) | low);
			index += 2;
		}
		byte_list
	}

	fn hex_digit(byte: u8) -> u8 {
		match byte {
			b'0'..=b'9' => byte - b'0',
			b'a'..=b'f' => byte - b'a' + 10,
			_ => panic!("16進数でない"),
		}
	}

	fn mixed_dict() -> Value {
		Value::Dict(vec![
			("a".to_string(), Value::I32(1)),
			("b".to_string(), Value::String("hi".to_string())),
			("c".to_string(), Value::Bool(true)),
			("d".to_string(), Value::Null),
			("e".to_string(), Value::I64(-2)),
			("f".to_string(), Value::Binary(vec![0x00, 0xFF, 0x10])),
			(
				"g".to_string(),
				Value::Array(vec![
					Value::I32(-1),
					Value::String("".to_string()),
					Value::Bool(false),
				]),
			),
		])
	}

	#[test]
	fn empty_dict_matches_c() {
		//C版生成: empty_dict
		let expected = from_hex("52534446000000000000");
		assert_eq!(encode(&Value::Dict(Vec::new())).unwrap(), expected);
		assert_eq!(decode(&expected).unwrap(), Value::Dict(Vec::new()));
	}

	#[test]
	fn empty_array_matches_c() {
		//C版生成: empty_array
		let expected = from_hex("52534446000100000000");
		assert_eq!(encode(&Value::Array(Vec::new())).unwrap(), expected);
		assert_eq!(decode(&expected).unwrap(), Value::Array(Vec::new()));
	}

	#[test]
	fn mixed_dict_matches_c() {
		//C版生成: mixed_dict(全型入り)
		let expected = from_hex("5253444600000000000700000001610600000001000000016202000000026869000000016303010000000164ff000000016507fffffffffffffffe0000000166100000000300ff100000000167010000000306ffffffff02000000000300");
		assert_eq!(encode(&mixed_dict()).unwrap(), expected);
		assert_eq!(decode(&expected).unwrap(), mixed_dict());
	}

	#[test]
	fn nested_array_matches_c() {
		//C版生成: nested_array(UTF-8文字列、大きなi64、i32の両端)
		let value = Value::Array(vec![
			Value::Dict(vec![
				("name".to_string(), Value::String("瑠海".to_string())),
				("id".to_string(), Value::I64(46564511564156)),
			]),
			Value::I32(2147483647),
			Value::I32(-2147483648),
		]);
		let expected = from_hex("525344460001000000030000000002000000046e616d650200000006e791a0e6b5b70000000269640700002a59a52bc17c067fffffff0680000000");
		assert_eq!(encode(&value).unwrap(), expected);
		assert_eq!(decode(&expected).unwrap(), value);
	}

	#[test]
	fn legacy_i8_i16_and_bool_byte() {
		//配列[i8 0xFF, i16 0xFFFF, bool 0x02, bool 0x00]。C版でも255、65535、false、falseになることを確認済み
		let data = from_hex("5253444600010000000404ff05ffff03020300");
		let expected = Value::Array(vec![
			Value::I32(255),
			Value::I32(65535),
			Value::Bool(false),
			Value::Bool(false),
		]);
		assert_eq!(decode(&data).unwrap(), expected);
	}

	#[test]
	fn duplicate_key_last_wins() {
		//辞書に"a"が2回出る形。C版でも1件に畳まれて後勝ちになることを確認済み
		let data = from_hex("525344460000000000020000000161060000000100000001610600000002");
		let expected = Value::Dict(vec![("a".to_string(), Value::I32(2))]);
		assert_eq!(decode(&data).unwrap(), expected);
	}

	#[test]
	fn root_must_be_dict_or_array() {
		assert!(encode(&Value::Null).is_err());
		assert!(encode(&Value::String("x".to_string())).is_err());
		assert!(encode(&Value::I32(1)).is_err());
		//ルートが文字列タグのバイト列は壊れたデータ
		let data = from_hex("5253444600020000000178");
		assert!(decode_stream(&data).is_err());
		assert!(decode(&data).is_err());
	}

	#[test]
	fn trailing_byte_list() {
		let mut data = encode(&mixed_dict()).unwrap();
		let frame_length = data.len();
		data.push(0x00);
		assert!(decode(&data).is_err());
		let (value, consumed) = decode_stream(&data).unwrap().unwrap();
		assert_eq!(value, mixed_dict());
		assert_eq!(consumed, frame_length);
	}

	#[test]
	fn stream_two_frame() {
		let mut data = encode(&Value::Dict(Vec::new())).unwrap();
		data.extend_from_slice(&encode(&mixed_dict()).unwrap());
		let (first, consumed) = decode_stream(&data).unwrap().unwrap();
		assert_eq!(first, Value::Dict(Vec::new()));
		let (second, second_consumed) = decode_stream(&data[consumed..]).unwrap().unwrap();
		assert_eq!(second, mixed_dict());
		assert_eq!(consumed + second_consumed, data.len());
	}

	#[test]
	fn every_prefix_is_incomplete() {
		let data = encode(&mixed_dict()).unwrap();
		for length in 0..data.len() {
			assert_eq!(decode_stream(&data[..length]).unwrap(), None);
			assert!(decode(&data[..length]).is_err());
		}
	}

	#[test]
	fn invalid_data_is_error() {
		//マジック不一致
		assert!(decode_stream(&from_hex("52534458")).is_err());
		assert!(decode_stream(&from_hex("58585858580000000000")).is_err());
		//未知の型タグ0x09
		assert!(decode(&from_hex("5253444600010000000109")).is_err());
		//文字列の長さが負数
		assert!(decode_stream(&from_hex("5253444600010000000102ffffffff")).is_err());
		//辞書の件数が負数
		assert!(decode_stream(&from_hex("5253444600ffffffff")).is_err());
		//文字列がUTF-8でない
		assert!(decode(&from_hex("525344460001000000010200000001ff")).is_err());
		//辞書キーがUTF-8でない
		assert!(decode(&from_hex("52534446000000000100000001ffff")).is_err());
	}

	#[test]
	fn depth_limit() {
		//配列128段+nullは深さ128で通る。129段はnullが深さ129になりエラー
		let mut ok_value = Value::Null;
		for _index in 0..128 {
			ok_value = Value::Array(vec![ok_value]);
		}
		let encoded = encode(&ok_value).unwrap();
		assert_eq!(decode(&encoded).unwrap(), ok_value);

		let mut deep_value = Value::Null;
		for _index in 0..129 {
			deep_value = Value::Array(vec![deep_value]);
		}
		assert!(encode(&deep_value).is_err());

		//手組みの深いバイト列もデータ不足ではなくエラーになる
		let mut byte_list: Vec<u8> = Vec::new();
		byte_list.extend_from_slice(&MAGIC_NUMBER);
		for _index in 0..200 {
			byte_list.extend_from_slice(&[0x01, 0x00, 0x00, 0x00, 0x01]);
		}
		byte_list.push(0xFF);
		assert!(decode_stream(&byte_list).is_err());
	}

	#[test]
	fn helper_method() {
		let mut value = mixed_dict();
		assert_eq!(value.get("a").unwrap().as_i64(), Some(1));
		assert_eq!(value.get("e").unwrap().as_i64(), Some(-2));
		assert_eq!(value.get("b").unwrap().as_str(), Some("hi"));
		assert_eq!(value.get("c").unwrap().as_bool(), Some(true));
		assert_eq!(value.get("d").unwrap().is_null(), true);
		assert_eq!(value.get("f").unwrap().as_binary(), Some(&[0x00, 0xFF, 0x10][..]));
		assert_eq!(value.get("g").unwrap().as_array().unwrap().len(), 3);
		assert_eq!(value.as_dict().unwrap().len(), 7);
		assert_eq!(value.get("missing"), None);
		assert_eq!(Value::I32(1).get("a"), None);
		assert_eq!(Value::String("x".to_string()).as_i64(), None);

		//setは既存キーを上書きし、順序は保つ
		assert_eq!(value.set("a", Value::I32(9)), true);
		assert_eq!(value.get("a").unwrap().as_i64(), Some(9));
		assert_eq!(value.as_dict().unwrap().len(), 7);
		assert_eq!(value.set("h", Value::Bool(false)), true);
		assert_eq!(value.as_dict().unwrap().len(), 8);
		assert_eq!(Value::Null.set("a", Value::Null), false);

		let mut array = Value::Array(Vec::new());
		assert_eq!(array.push(Value::I32(1)), true);
		assert_eq!(array.as_array().unwrap().len(), 1);
		assert_eq!(Value::Null.push(Value::Null), false);
	}
}
