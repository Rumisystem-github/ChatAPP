//rumichat-legacy:古い環境向け。GTK2で最小機能、TLSだけ最新(OpenSSL vendored)
use gtk::prelude::*;

fn main() {
	gtk::init().expect("GTK初期化に失敗");
	let window = gtk::Window::new(gtk::WindowType::Toplevel);
	window.set_title("rumichat-legacy");
	window.set_default_size(800, 600);
	let label = gtk::Label::new(Some("rumichat-legacy (GTK2)"));
	window.add(&label);
	window.connect_delete_event(|_, _| {
		gtk::main_quit();
		gtk::glib::Propagation::Stop
	});
	window.show_all();
	gtk::main();
}
