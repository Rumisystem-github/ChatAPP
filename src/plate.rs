//AuroraGlassのPLATE。半透明+ぼかし(backDrop blur)を実現するカスタムウィジェット。
//GTKのCSSにはbackdrop-filterが無いため、snapshotで背景テクスチャの
//自分の位置に当たる部分を切り取り、GSKのblurノードでぼかして描く。
//背景は将来画像を設定できるよう、テクスチャ差し替え式にしてある
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};
use std::cell::RefCell;

thread_local! {
	static BACKGROUND: RefCell<Option<gtk::gdk_pixbuf::Pixbuf>> =
		const { RefCell::new(None) };
	//AuroraGlassテーマのときだけぼかしを描く
	static ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
	//背景の世代。変更のたびに増やしてテクスチャキャッシュを無効化する
	static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub fn set_enabled(enabled: bool) {
	ENABLED.with(|flag| flag.set(enabled));
}

pub fn set_background_pixbuf(pixbuf: Option<gtk::gdk_pixbuf::Pixbuf>) {
	BACKGROUND.with(|background| {
		*background.borrow_mut() = pixbuf;
	});
	GENERATION.with(|generation| generation.set(generation.get() + 1));
}

//単色背景
pub fn set_background_solid(color: (f64, f64, f64)) {
	set_background_pixbuf(Some(solid_pixbuf(color, color)));
}

//2色グラデーション背景(左上から右下)
pub fn set_background_gradient(from: (f64, f64, f64), to: (f64, f64, f64)) {
	set_background_pixbuf(Some(solid_pixbuf(from, to)));
}

fn solid_pixbuf(from: (f64, f64, f64), to: (f64, f64, f64)) -> gtk::gdk_pixbuf::Pixbuf {
	let width = 640i32;
	let height = 400i32;
	let mut data = Vec::with_capacity((width * height * 4) as usize);
	for y in 0..height {
		for x in 0..width {
			let t = (x as f64 / width as f64 + y as f64 / height as f64) / 2.0;
			let mix = |a: f64, b: f64| ((a + (b - a) * t) * 255.0) as u8;
			data.extend_from_slice(&[
				mix(from.0, to.0),
				mix(from.1, to.1),
				mix(from.2, to.2),
				255,
			]);
		}
	}
	gtk::gdk_pixbuf::Pixbuf::from_bytes(
		&glib::Bytes::from(&data),
		gtk::gdk_pixbuf::Colorspace::Rgb,
		true,
		8,
		width,
		height,
		width * 4,
	)
}

//背景画像を設定する。Noneで既定のオーロラグラデーション
pub fn set_background_image(path: Option<&std::path::Path>) {
	let pixbuf = match path {
		//VRAMを食わないよう、背景画像は最大1920x1080へ縮小して読む
		Some(path) => {
			gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, 1920, 1080, true).ok()
		}
		None => None,
	};
	//世代も進める。直接BACKGROUNDへ書くとテクスチャキャッシュが
	//古い背景のまま残り、画像変更・既定へ戻すときにぼかしが追従しない
	set_background_pixbuf(pixbuf);
}

fn background_pixbuf(use_custom: bool) -> gtk::gdk_pixbuf::Pixbuf {
	if use_custom {
		if let Some(pixbuf) =
			BACKGROUND.with(|background| background.borrow().clone())
		{
			return pixbuf;
		}
	}
	thread_local! {
		static GRADIENT: RefCell<Option<gtk::gdk_pixbuf::Pixbuf>> =
			const { RefCell::new(None) };
	}
	if let Some(pixbuf) = GRADIENT.with(|gradient| gradient.borrow().clone()) {
		return pixbuf;
	}
	let pixbuf = {
			//サイトのbodyと同じ3方向グラデーションを画像として生成する
			let width = 1280i32;
			let height = 800i32;
			let mut data = Vec::with_capacity((width * height * 4) as usize);
			for y in 0..height {
				for x in 0..width {
					let fx = x as f64 / width as f64;
					let fy = y as f64 / height as f64;
					let pink = ((fx + (1.0 - fy)) / 2.0).clamp(0.0, 1.0);
					let green = (((1.0 - fx) + (1.0 - fy)) / 2.0).clamp(0.0, 1.0);
					let blue = ((fx + fy) / 2.0).clamp(0.0, 1.0);
					let base = (244.0, 251.0, 250.0);
					let mix = |base: f64, color: f64, alpha: f64| {
						base + (color - base) * alpha * 0.45
					};
					let r = mix(mix(mix(base.0, 255.0, pink), 209.0, green), 219.0, blue);
					let g = mix(mix(mix(base.1, 218.0, pink), 255.0, green), 219.0, blue);
					let b = mix(mix(mix(base.2, 218.0, pink), 209.0, green), 255.0, blue);
					data.extend_from_slice(&[r as u8, g as u8, b as u8, 255]);
				}
			}
			gtk::gdk_pixbuf::Pixbuf::from_bytes(
				&glib::Bytes::from(&data),
				gtk::gdk_pixbuf::Colorspace::Rgb,
				true,
				8,
				width,
				height,
				width * 4,
			)
	};
	GRADIENT.with(|gradient| {
		*gradient.borrow_mut() = Some(pixbuf.clone());
	});
	pixbuf
}

//背景テクスチャ。ぼかし自体はGSKのblurノードでGPU側にやらせる
fn background_texture(use_custom: bool) -> gdk::Texture {
	thread_local! {
		static TEXTURE: RefCell<Option<(u64, gdk::Texture)>> =
			const { RefCell::new(None) };
	}
	let pixbuf = background_pixbuf(use_custom);
	//同じpixbufならテクスチャを使い回す(毎フレームのアップロード回避)
	let key = GENERATION.with(|generation| generation.get()) * 2 + use_custom as u64;
	if let Some(texture) = TEXTURE.with(|cache| {
		cache
			.borrow()
			.as_ref()
			.and_then(|(cached_key, texture)| {
				if *cached_key == key {
					Some(texture.clone())
				} else {
					None
				}
			})
	}) {
		return texture;
	}
	let texture = gdk::Texture::for_pixbuf(&pixbuf);
	TEXTURE.with(|cache| {
		*cache.borrow_mut() = Some((key, texture.clone()));
	});
	texture
}

mod imp {
	use super::*;

	pub struct Plate {
		//カスタム背景を使うか。メインウィンドウ以外はテーマ既定にする
		pub use_custom_background: std::cell::Cell<bool>,
	}

	impl Default for Plate {
		fn default() -> Self {
			Self {
				use_custom_background: std::cell::Cell::new(true),
			}
		}
	}

	#[glib::object_subclass]
	impl ObjectSubclass for Plate {
		const NAME: &'static str = "RumiPlate";
		type Type = super::Plate;
		type ParentType = gtk::Box;
	}

	impl ObjectImpl for Plate {
		fn constructed(&self) {
			self.parent_constructed();
			//窓の縦リサイズでは自分の割り当てが変わらず再描画されないため、
			//ルートのサイズ変更で明示的に描き直す(ぼかしの残存防止)
			let widget = self.obj().clone();
			let last_size = std::rc::Rc::new(std::cell::Cell::new((0, 0)));
			widget.add_tick_callback(move |widget, _| {
				if let Some(root) = widget.root() {
					let root_widget: &gtk::Widget = root.upcast_ref();
					let size = (root_widget.width(), root_widget.height());
					if last_size.get() != size {
						last_size.set(size);
						widget.queue_draw();
					}
				}
				glib::ControlFlow::Continue
			});
		}
	}
	impl WidgetImpl for Plate {
		fn snapshot(&self, snapshot: &gtk::Snapshot) {
			let widget = self.obj();
			let width = widget.width() as f32;
			let height = widget.height() as f32;
			if width <= 0.0 || height <= 0.0 {
				self.parent_snapshot(snapshot);
				return;
			}
			if ENABLED.with(|flag| flag.get()) == false {
				self.parent_snapshot(snapshot);
				return;
			}
			let bounds = graphene::Rect::new(0.0, 0.0, width, height);
			let rounded = gsk::RoundedRect::from_rect(bounds, 5.0);
			snapshot.push_rounded_clip(&rounded);
			//背景のうち自分の位置に当たる部分をぼかして描く
			if let Some(root) = widget.root() {
				let root_widget: &gtk::Widget = root.upcast_ref();
				if let Some((offset_x, offset_y)) =
					widget.translate_coordinates(root_widget, 0.0, 0.0)
				{
					let root_width = root_widget.width() as f32;
					let root_height = root_widget.height() as f32;
					let texture = background_texture(self.use_custom_background.get());
					//背景を窓へcoverで合わせ、GSKのblurノード(GPU)でぼかす
					let scale = (root_width / texture.width() as f32)
						.max(root_height / texture.height() as f32);
					let draw_width = texture.width() as f32 * scale;
					let draw_height = texture.height() as f32 * scale;
					snapshot.push_blur(14.0);
					snapshot.append_texture(
						&texture,
						&graphene::Rect::new(
							-offset_x as f32 - (draw_width - root_width) / 2.0,
							-offset_y as f32 - (draw_height - root_height) / 2.0,
							draw_width,
							draw_height,
						),
					);
					snapshot.pop();
				}
			}
			//半透明の白グラデーションを重ねる(PLATEのbackground-image相当)
			snapshot.append_linear_gradient(
				&bounds,
				&graphene::Point::new(0.0, 0.0),
				&graphene::Point::new(width, height),
				&[
					gsk::ColorStop::new(0.0, gdk::RGBA::new(0.83, 1.0, 0.99, 0.75)),
					gsk::ColorStop::new(
						0.5,
						gdk::RGBA::new(1.0, 1.0, 1.0, 0.65),
					),
					gsk::ColorStop::new(
						1.0,
						gdk::RGBA::new(1.0, 0.93, 0.95, 0.75),
					),
				],
			);
			snapshot.pop();
			//子ウィジェットとCSSの枠線・影は親(Box)の描画に任せる
			self.parent_snapshot(snapshot);
		}
	}
	impl BoxImpl for Plate {}
}

glib::wrapper! {
	pub struct Plate(ObjectSubclass<imp::Plate>)
		@extends gtk::Box, gtk::Widget,
		@implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl Plate {
	pub fn set_use_custom_background(&self, use_custom: bool) {
		self.imp().use_custom_background.set(use_custom);
	}

	pub fn new(orientation: gtk::Orientation, spacing: i32) -> Plate {
		let plate: Plate = glib::Object::new();
		plate.set_orientation(orientation);
		plate.set_spacing(spacing);
		plate.add_css_class("plate");
		plate
	}
}
