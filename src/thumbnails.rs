use crate::mpd::{getField, musicDir, quote, Client, Error};
use image::codecs::jpeg::JpegEncoder;
use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

const SIZE: u32 = 96;
const QUALITY: u8 = 80;
const JPEG_START: [u8; 2] = [0xff, 0xd8];
const JPEG_END: [u8; 2] = [0xff, 0xd9];

#[derive(Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Subject {
	Song { file: String },
	Album { album: String, artist: String },
}

struct Song {
	file: String,
	artist: String,
	album: String,
	modified: String,
}

pub struct Thumbnails {
	port: u16,
	music: PathBuf,
	folder: PathBuf,
	without_cover: Mutex<HashSet<(String, String)>>,
}

impl Thumbnails {
	pub fn new(port: u16, data_dir: &Path) -> Self {
		Thumbnails {
			port,
			music: musicDir(data_dir),
			folder: data_dir.join("covers"),
			without_cover: Mutex::default(),
		}
	}

	pub fn find(&self, subject: &Subject) -> Option<Vec<u8>> {
		let song = self.findSong(subject).ok()??;
		self.findCover(&song)
	}

	fn findSong(&self, subject: &Subject) -> Result<Option<Song>, Error> {
		let mut client = Client::connect(self.port)?;
		let fields = match subject {
			Subject::Song { file } => client.run(&["lsinfo", file])?,
			Subject::Album { album, artist } => {
				let filter = format!("((album == {}) AND (albumartist == {}))", quote(album), quote(artist));
				client.run(&["find", &filter, "window", "0:1"])?
			}
		};
		let read = |name| getField(&fields, name).unwrap_or_default().to_string();
		let song = Song {
			file: read("file"),
			artist: getField(&fields, "AlbumArtist").map_or_else(|| read("Artist"), str::to_string),
			album: read("Album"),
			modified: read("Last-Modified"),
		};
		let is_right = match subject {
			Subject::Song { file } => song.file == *file,
			Subject::Album { .. } => true,
		};
		Ok((is_right && !song.file.is_empty()).then_some(song))
	}

	fn findCover(&self, song: &Song) -> Option<Vec<u8>> {
		let path = self.folder.join(nameCover(song));
		if let Some(cover) = readCover(&path) {
			return Some(cover);
		}
		// One at a time, so that large covers cannot fill the memory of the Pi
		let mut without_cover = self.without_cover.lock().unwrap_or_else(PoisonError::into_inner);
		let version = (song.file.clone(), song.modified.clone());
		if without_cover.contains(&version) {
			return None;
		}
		if let Some(cover) = readCover(&path) {
			return Some(cover);
		}
		// MPD answers nobody else while it reads a cover, so this reads the file itself
		let picture = match readPicture(&self.music.join(&song.file)) {
			Ok(picture) => picture,
			Err(error) => {
				eprintln!("!! could not read {}: {error}", song.file);
				return None;
			}
		};
		let Some(cover) = picture.and_then(|picture| shrink(&picture)) else {
			without_cover.insert(version);
			return None;
		};
		if let Err(error) = fs::create_dir_all(&self.folder).and_then(|_| fs::write(&path, &cover)) {
			eprintln!("!! could not save a small cover: {error}");
		}
		Some(cover)
	}
}

fn nameCover(song: &Song) -> String {
	let mut hasher = DefaultHasher::new();
	if song.album.is_empty() {
		song.file.hash(&mut hasher);
	} else {
		(&song.artist, &song.album).hash(&mut hasher);
	}
	format!("{:016x}.jpg", hasher.finish())
}

// A power cut can leave a file without its end
fn readCover(path: &Path) -> Option<Vec<u8>> {
	let cover = fs::read(path).ok()?;
	(cover.starts_with(&JPEG_START) && cover.ends_with(&JPEG_END)).then_some(cover)
}

fn readPicture(path: &Path) -> io::Result<Option<Vec<u8>>> {
	let file = Probe::open(path)
		.and_then(|probe| Ok(probe.guess_file_type()?))
		.and_then(|probe| probe.options(ParseOptions::new().read_properties(false)).read())
		.map_err(io::Error::other)?;
	let picture = file.tags().iter().find_map(|tag| tag.pictures().first());
	Ok(picture.map(|picture| picture.data().to_vec()))
}

fn shrink(picture: &[u8]) -> Option<Vec<u8>> {
	let picture = image::load_from_memory(picture).ok()?;
	let (width, height) = (picture.width(), picture.height());
	let side = width.min(height);
	let square = picture.crop_imm((width - side) / 2, (height - side) / 2, side, side);
	let small = square.thumbnail_exact(SIZE, SIZE).into_rgb8();
	let mut cover = Vec::new();
	small
		.write_with_encoder(JpegEncoder::new_with_quality(&mut cover, QUALITY))
		.ok()?;
	Some(cover)
}

#[cfg(test)]
mod tests {
	use super::*;
	use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
	use lofty::config::WriteOptions;
	use lofty::picture::{MimeType, Picture};
	use lofty::tag::{Tag, TagExt, TagType};
	use std::io::Cursor;

	#[test]
	fn shrinksTheMiddleOfAPicture() {
		let picture = RgbImage::from_fn(600, 300, |x, _| {
			if (150..450).contains(&x) {
				Rgb([200, 0, 0])
			} else {
				Rgb([0, 0, 200])
			}
		});
		let mut data = Cursor::new(Vec::new());
		DynamicImage::from(picture)
			.write_to(&mut data, ImageFormat::Png)
			.unwrap();
		let cover = shrink(data.get_ref()).unwrap();
		let small = image::load_from_memory(&cover).unwrap().into_rgb8();
		assert_eq!(small.dimensions(), (SIZE, SIZE));
		assert!([0, SIZE - 1]
			.iter()
			.all(|x| small.get_pixel(*x, 50)[0] > 150 && small.get_pixel(*x, 50)[2] < 60));
		assert!(shrink(b"not a picture").is_none());
	}

	#[test]
	fn ignoresDamagedCovers() {
		let path = std::env::temp_dir().join(format!("hi-pi-cover-{}.jpg", std::process::id()));
		for (data, is_whole) in [
			(&[0xff, 0xd8, 1, 2, 0xff, 0xd9][..], true),
			(&[0xff, 0xd8, 1, 2], false),
			(&[0, 0, 0, 0], false),
			(&[], false),
		] {
			fs::write(&path, data).unwrap();
			assert_eq!(readCover(&path).is_some(), is_whole, "{data:?}");
		}
		fs::remove_file(&path).unwrap();
	}

	#[test]
	fn checksAChangedSongAgain() {
		let folder = std::env::temp_dir().join(format!("hi-pi-thumbnails-{}", std::process::id()));
		let thumbnails = Thumbnails::new(0, &folder);
		fs::create_dir_all(&thumbnails.music).unwrap();
		let path = thumbnails.music.join("one.wav");
		let header =
			b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x44\xac\0\0\x88\x58\x01\0\x02\0\x10\0data\x04\0\0\0\0\0\0\0";
		fs::write(&path, header).unwrap();
		let song = |modified: &str| Song {
			file: "one.wav".into(),
			artist: String::new(),
			album: String::new(),
			modified: modified.into(),
		};
		assert_eq!(thumbnails.findCover(&song("Monday")), None);

		let mut data = Cursor::new(Vec::new());
		RgbImage::new(100, 100).write_to(&mut data, ImageFormat::Png).unwrap();
		let mut tag = Tag::new(TagType::Id3v2);
		let picture = Picture::unchecked(data.into_inner()).mime_type(MimeType::Png);
		tag.push_picture(picture.build());
		tag.save_to_path(&path, WriteOptions::default()).unwrap();
		assert_eq!(thumbnails.findCover(&song("Monday")), None);
		assert!(thumbnails.findCover(&song("Tuesday")).is_some());
		fs::remove_dir_all(&folder).unwrap();
	}

	#[test]
	fn sharesACoverWithinAnAlbum() {
		let name = |file: &str, artist: &str, album: &str| {
			nameCover(&Song {
				file: file.into(),
				artist: artist.into(),
				album: album.into(),
				modified: String::new(),
			})
		};
		assert_eq!(name("one", "Queen", "Jazz"), name("two", "Queen", "Jazz"));
		assert_ne!(name("one", "Queen", "Jazz"), name("one", "Someone", "Jazz"));
		assert_ne!(name("one", "Queen", ""), name("two", "Queen", ""));
	}
}
