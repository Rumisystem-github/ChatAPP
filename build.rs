fn main() {
	//openssl-sysがBCryptGenRandomを使うため、Windowsではbcryptをリンクする
	if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
		//rustc-link-libは静的ライブラリより前に来て順序で負けるため、
		//リンク引数として最後に付ける
		println!("cargo:rustc-link-arg=-lbcrypt");
	}
}
