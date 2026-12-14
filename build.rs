fn main() {
	//openssl-sysがBCryptGenRandomを使うため、Windowsではbcryptをリンクする
	if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
		println!("cargo:rustc-link-lib=bcrypt");
	}
}
