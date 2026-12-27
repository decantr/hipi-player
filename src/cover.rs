use image::imageops::FilterType;
use slint::{Rgb8Pixel, SharedPixelBuffer};

const COVER_SIZE: u32 = 640;

pub type Pixels = SharedPixelBuffer<Rgb8Pixel>;

pub fn decodeCover(data: &[u8]) -> Option<Pixels> {
	if data.is_empty() {
		return None;
	}
	let cover = match image::load_from_memory(data) {
		Ok(cover) => cover,
		Err(error) => {
			eprintln!("!! ignored cover art: {error}");
			return None;
		}
	};
	let size = cover.width().min(cover.height()).min(COVER_SIZE);
	let cover = cover.resize_to_fill(size, size, FilterType::Triangle).into_rgb8();
	Some(SharedPixelBuffer::clone_from_slice(cover.as_raw(), size, size))
}
