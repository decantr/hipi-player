use crate::mpd::{getField, musicDir, quote, Client};
use crate::playlists::loadPlaylists;
use crate::worker::playlistDir;
use image::codecs::jpeg::JpegEncoder;
use image::{imageops, Rgb, RgbImage};
use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use serde::Deserialize;
use std::collections::HashSet;
use std::f32::consts::PI;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

const SIZE: u32 = 96;
const QUALITY: u8 = 80;
const ALBUM_LIMIT: usize = 12;
const COLOURS: [[f32; 3]; 6] = [
	[226.0, 54.0, 30.0],
	[240.0, 128.0, 13.0],
	[31.0, 191.0, 148.0],
	[26.0, 153.0, 230.0],
	[102.0, 45.0, 210.0],
	[222.0, 32.0, 134.0],
];
const JPEG_START: [u8; 2] = [0xff, 0xd8];
const JPEG_END: [u8; 2] = [0xff, 0xd9];

#[derive(Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Subject {
	Song { file: String },
	Album { album: String, artist: String },
	Playlist { playlist: String },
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
	playlists: PathBuf,
	without_cover: Mutex<HashSet<(String, String)>>,
}

impl Thumbnails {
	pub fn new(port: u16, data_dir: &Path) -> Self {
		Thumbnails {
			port,
			music: musicDir(data_dir),
			folder: data_dir.join("covers"),
			playlists: playlistDir(data_dir),
			without_cover: Mutex::default(),
		}
	}

	pub fn find(&self, subject: &Subject) -> Option<Vec<u8>> {
		let song = match subject {
			Subject::Song { file } => self.findSong(&["lsinfo", file]).filter(|song| song.file == *file),
			Subject::Album { album, artist } => {
				let filter = format!("((album == {}) AND (albumartist == {}))", quote(album), quote(artist));
				self.findSong(&["find", &filter, "window", "0:1"])
			}
			Subject::Playlist { playlist } => return self.drawPlaylist(playlist),
		};
		self.findCover(&song?)
	}

	fn drawPlaylist(&self, name: &str) -> Option<Vec<u8>> {
		let playlists = loadPlaylists(&self.playlists);
		let playlist = playlists.iter().find(|playlist| playlist.name == name)?;
		let mut albums = HashSet::new();
		let songs = playlist.songs.iter().filter(|song| {
			let is_single = song.album.is_empty();
			albums.insert(if is_single { &song.file } else { &song.album })
		});
		let mut covers = Vec::new();
		for song in songs.take(ALBUM_LIMIT) {
			let cover = self.find(&Subject::Song {
				file: song.file.clone(),
			});
			covers.extend(cover.filter(|cover| !covers.contains(cover)));
			if covers.len() == 4 {
				return encode(&drawCollage(&covers)?);
			}
		}
		covers.into_iter().next().or_else(|| encode(&drawPattern(name)))
	}

	fn findSong(&self, command: &[&str]) -> Option<Song> {
		let fields = Client::connect(self.port).ok()?.run(command).ok()?;
		let read = |name| getField(&fields, name).unwrap_or_default().to_string();
		Some(Song {
			file: getField(&fields, "file")?.to_string(),
			artist: getField(&fields, "AlbumArtist").map_or_else(|| read("Artist"), str::to_string),
			album: read("Album"),
			modified: read("Last-Modified"),
		})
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
	encode(&square.thumbnail_exact(SIZE, SIZE).into_rgb8())
}

fn drawCollage(covers: &[Vec<u8>]) -> Option<RgbImage> {
	let half = SIZE / 2;
	let mut collage = RgbImage::new(SIZE, SIZE);
	for (index, cover) in (0..).zip(covers) {
		let cover = image::load_from_memory(cover).ok()?.thumbnail_exact(half, half);
		let (x, y) = (index % 2 * half, index / 2 * half);
		imageops::replace(&mut collage, &cover.into_rgb8(), x.into(), y.into());
	}
	Some(collage)
}

fn drawPattern(name: &str) -> RgbImage {
	let mut hasher = DefaultHasher::new();
	name.hash(&mut hasher);
	let choice = hasher.finish() as usize % (6 * COLOURS.len());
	let (shape, colour) = (choice % 6, COLOURS[choice / 6]);
	// Drawn at twice the size, because shrinking it makes the edges smooth
	let large = RgbImage::from_fn(SIZE * 2, SIZE * 2, |x, y| {
		let (x, y) = (x as f32 / (SIZE * 2) as f32, y as f32 / (SIZE * 2) as f32);
		let shade = 1.0 - 0.275 * (x + y);
		let light = findLight(shape, x, y);
		Rgb(colour.map(|part| {
			let bright = part + (255.0 - part) * 0.65;
			(part * shade * (1.0 - light) + bright * light) as u8
		}))
	});
	imageops::thumbnail(&large, SIZE, SIZE)
}

fn findLight(shape: usize, x: f32, y: f32) -> f32 {
	let (across, down) = (x - 0.5, y - 0.5);
	let (is_lit, light) = match shape {
		0 => {
			let (column, row) = ((x * 3.0).floor(), (y * 3.0).floor());
			let distance = (x * 3.0 - column - 0.5).hypot(y * 3.0 - row - 0.5);
			(distance < 0.45, 0.25 + (column + row) * 0.18)
		}
		1 => {
			let distance = across.hypot(y - 1.0);
			((distance * 6.0) as u32 % 2 == 1, 1.0 - distance * 0.7)
		}
		2 => ((down.atan2(across) * 12.0 / PI).floor() % 2.0 == 0.0, 0.7),
		3 => {
			let step = (x * 8.0).floor();
			(y > 0.85 - step * 0.1, 0.35 + step * 0.08)
		}
		4 => {
			let (along, beside) = (across * 0.88 - down * 0.47, across * 0.47 + down * 0.88);
			let is_ring = ((along / 0.44).hypot(beside / 0.17) - 1.0).abs() < 0.14;
			(is_ring || across.hypot(down) < 0.21, 1.0)
		}
		_ => {
			let height = y + (x * 2.0 * PI).sin() * 0.12;
			(height > 0.6, if height > 0.75 { 0.9 } else { 0.5 })
		}
	};
	if is_lit {
		light
	} else {
		0.0
	}
}

fn encode(picture: &RgbImage) -> Option<Vec<u8>> {
	let mut cover = Vec::new();
	picture
		.write_with_encoder(JpegEncoder::new_with_quality(&mut cover, QUALITY))
		.ok()?;
	Some(cover)
}

#[cfg(test)]
mod tests {
	use super::*;
	use image::{DynamicImage, ImageFormat};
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
	fn drawsACollage() {
		let build = |red, green| encode(&RgbImage::from_pixel(SIZE, SIZE, Rgb([red, green, 0]))).unwrap();
		let collage = drawCollage(&[build(0, 0), build(250, 0), build(0, 250), build(250, 250)]).unwrap();
		for (x, y, red, green) in [(20, 20, 0, 0), (70, 20, 250, 0), (20, 70, 0, 250), (70, 70, 250, 250)] {
			let Rgb([is_red, is_green, _]) = *collage.get_pixel(x, y);
			assert!(is_red.abs_diff(red) < 10 && is_green.abs_diff(green) < 10, "{x} {y}");
		}
	}

	#[test]
	fn drawsAPatternForEachName() {
		let patterns: HashSet<_> = (0..500).map(|name| drawPattern(&name.to_string()).into_raw()).collect();
		assert_eq!(patterns.len(), 6 * COLOURS.len());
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
