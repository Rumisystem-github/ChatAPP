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
	//ぼかし済み背景のキャッシュ。(窓幅, 窓高さ, 世代, テクスチャ)。
	//リサイズ・表示・画像変更のときだけ再計算し、描画時は貼るだけにする
	static BLURRED: RefCell<Option<(i32, i32, u64, gdk::Texture)>> =
		const { RefCell::new(None) };
	static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
	//AuroraGlassテーマのときだけぼかしを描く
	static ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

pub fn set_enabled(enabled: bool) {
	ENABLED.with(|flag| flag.set(enabled));
}

//背景画像を設定する(将来の設定画面用)。Noneで既定のオーロラグラデーション
#[allow(dead_code)]
pub fn set_background_image(path: Option<&std::path::Path>) {
	let pixbuf = match path {
		Some(path) => gtk::gdk_pixbuf::Pixbuf::from_file(path).ok(),
		None => None,
	};
	BACKGROUND.with(|background| {
		*background.borrow_mut() = pixbuf;
	});
	GENERATION.with(|generation| generation.set(generation.get() + 1));
}

fn background_pixbuf() -> gtk::gdk_pixbuf::Pixbuf {
	if let Some(pixbuf) = BACKGROUND.with(|background| background.borrow().clone()) {
		return pixbuf;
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

//窓サイズに合わせたぼかし済み背景テクスチャ。
//背景を窓へcoverで合わせ、半分の解像度でガウス近似(ボックスぼかし3回)を
//かけてキャッシュする。計算はサイズか画像が変わったときだけ
fn blurred_background_texture(root_width: i32, root_height: i32) -> gdk::Texture {
	let generation = GENERATION.with(|generation| generation.get());
	if let Some(texture) = BLURRED.with(|blurred| {
		blurred.borrow().as_ref().and_then(|(width, height, cached_generation, texture)| {
			//リサイズ中は多少サイズがずれても前のぼかしを伸ばして貼る。
			//毎フレーム再計算するとリサイズが重くなるため
			if (*width - root_width).abs() <= 64
				&& (*height - root_height).abs() <= 64
				&& *cached_generation == generation
			{
				Some(texture.clone())
			} else {
				None
			}
		})
	}) {
		return texture;
	}
	let source = background_pixbuf();
	//1/4の解像度で処理する(ぼかし半径も1/4にする)
	let half_width = (root_width / 4).max(1);
	let half_height = (root_height / 4).max(1);
	let scale = (half_width as f64 / source.width() as f64)
		.max(half_height as f64 / source.height() as f64);
	let scaled_width = ((source.width() as f64 * scale) as i32).max(1);
	let scaled_height = ((source.height() as f64 * scale) as i32).max(1);
	let scaled = source
		.scale_simple(
			scaled_width,
			scaled_height,
			gtk::gdk_pixbuf::InterpType::Bilinear,
		)
		.unwrap_or(source);
	let crop_x = ((scaled.width() - half_width) / 2).max(0);
	let crop_y = ((scaled.height() - half_height) / 2).max(0);
	let cropped = scaled.new_subpixbuf(
		crop_x,
		crop_y,
		half_width.min(scaled.width()),
		half_height.min(scaled.height()),
	);
	let blurred = box_blur(&cropped, 4);
	let texture = gdk::Texture::for_pixbuf(&blurred);
	BLURRED.with(|blurred_cache| {
		*blurred_cache.borrow_mut() =
			Some((root_width, root_height, generation, texture.clone()));
	});
	texture
}

//ボックスぼかしを3回かけるとガウスぼかしに近づく。
//縮小して拡大するだけだと画質が悪いだけになるため、ちゃんと畳み込む
fn box_blur(source: &gtk::gdk_pixbuf::Pixbuf, radius: i32) -> gtk::gdk_pixbuf::Pixbuf {
	let width = source.width();
	let height = source.height();
	let channels = source.n_channels();
	let rowstride = source.rowstride();
	let pixels = source.read_pixel_bytes();
	let mut data: Vec<u8> = Vec::with_capacity((width * height * 4) as usize);
	for y in 0..height {
		for x in 0..width {
			let offset = (y * rowstride + x * channels) as usize;
			let r = pixels.get(offset).copied().unwrap_or(0);
			let g = pixels.get(offset + 1).copied().unwrap_or(0);
			let b = pixels.get(offset + 2).copied().unwrap_or(0);
			let a = if channels >= 4 {
				pixels.get(offset + 3).copied().unwrap_or(255)
			} else {
				255
			};
			data.extend_from_slice(&[r, g, b, a]);
		}
	}
	for _ in 0..3 {
		data = box_blur_pass(&data, width, height, radius, true);
		data = box_blur_pass(&data, width, height, radius, false);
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

//1方向のボックスぼかし(スライディングウィンドウでO(n))
fn box_blur_pass(
	data: &[u8],
	width: i32,
	height: i32,
	radius: i32,
	horizontal: bool,
) -> Vec<u8> {
	let mut result = vec![0u8; data.len()];
	let (outer, inner) = if horizontal {
		(height, width)
	} else {
		(width, height)
	};
	let index = |outer_pos: i32, inner_pos: i32| -> usize {
		let (x, y) = if horizontal {
			(inner_pos, outer_pos)
		} else {
			(outer_pos, inner_pos)
		};
		((y * width + x) * 4) as usize
	};
	for outer_pos in 0..outer {
		let mut sum = [0i32; 4];
		let window = radius * 2 + 1;
		for i in -radius..=radius {
			let pos = i.clamp(0, inner - 1);
			let offset = index(outer_pos, pos);
			for channel in 0..4 {
				sum[channel] += data[offset + channel] as i32;
			}
		}
		for inner_pos in 0..inner {
			let offset = index(outer_pos, inner_pos);
			for channel in 0..4 {
				result[offset + channel] = (sum[channel] / window) as u8;
			}
			let remove_pos = (inner_pos - radius).clamp(0, inner - 1);
			let add_pos = (inner_pos + radius + 1).clamp(0, inner - 1);
			let remove_offset = index(outer_pos, remove_pos);
			let add_offset = index(outer_pos, add_pos);
			for channel in 0..4 {
				sum[channel] +=
					data[add_offset + channel] as i32 - data[remove_offset + channel] as i32;
			}
		}
	}
	result
}

mod imp {
	use super::*;

	#[derive(Default)]
	pub struct Plate;

	#[glib::object_subclass]
	impl ObjectSubclass for Plate {
		const NAME: &'static str = "RumiPlate";
		type Type = super::Plate;
		type ParentType = gtk::Box;
	}

	impl ObjectImpl for Plate {}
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
					let texture = blurred_background_texture(
						root_width as i32,
						root_height as i32,
					);
					//ぼかし済み背景を、自分の位置に当たる分だけずらして貼る
					snapshot.append_texture(
						&texture,
						&graphene::Rect::new(
							-offset_x as f32,
							-offset_y as f32,
							root_width,
							root_height,
						),
					);
				}
			}
			//半透明の白グラデーションを重ねる(PLATEのbackground-image相当)
			snapshot.append_linear_gradient(
				&bounds,
				&graphene::Point::new(0.0, 0.0),
				&graphene::Point::new(width, height),
				&[
					gsk::ColorStop::new(0.0, gdk::RGBA::new(1.0, 1.0, 1.0, 0.55)),
					gsk::ColorStop::new(
						0.5,
						gdk::RGBA::new(0.66, 0.93, 0.92, 0.28),
					),
					gsk::ColorStop::new(
						1.0,
						gdk::RGBA::new(1.0, 0.84, 0.89, 0.28),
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
	pub fn new(orientation: gtk::Orientation, spacing: i32) -> Plate {
		let plate: Plate = glib::Object::new();
		plate.set_orientation(orientation);
		plate.set_spacing(spacing);
		plate.add_css_class("plate");
		plate
	}
}
