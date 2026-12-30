use crate::settings::saveSetting;
use std::fs::{self, File};
use std::io;
use std::path::Path;

pub const FAVOURITES: &str = "Favourites";
const NAME_LIMIT: usize = 60;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SavedSong {
	pub file: String,
	pub title: String,
	pub artist: String,
	pub album: String,
	pub seconds: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Playlist {
	pub name: String,
	pub songs: Vec<SavedSong>,
}

impl Playlist {
	pub fn new(name: &str) -> Self {
		Playlist {
			name: name.to_string(),
			songs: Vec::new(),
		}
	}

	pub fn has(&self, file: &str) -> bool {
		self.songs.iter().any(|song| song.file == file)
	}
}

pub fn loadPlaylists(folder: &Path) -> Vec<Playlist> {
	let Ok(entries) = fs::read_dir(folder) else {
		return Vec::new();
	};
	let mut playlists: Vec<_> = entries
		.flatten()
		.map(|entry| entry.path())
		.filter(|path| path.extension().is_some_and(|extension| extension == "m3u"))
		.filter_map(|path| {
			let name = path.file_stem()?.to_str()?.to_string();
			match fs::read(&path) {
				Ok(text) => Some(Playlist {
					name,
					songs: parseSongs(&String::from_utf8_lossy(&text)),
				}),
				Err(error) => {
					eprintln!("!! could not read the playlist {name}: {error}");
					None
				}
			}
		})
		.collect();
	sortPlaylists(&mut playlists);
	playlists
}

pub fn sortPlaylists(playlists: &mut [Playlist]) {
	playlists.sort_by_key(|playlist| playlist.name.to_lowercase());
}

pub fn savePlaylist(folder: &Path, playlist: &Playlist) -> io::Result<()> {
	fs::create_dir_all(folder)?;
	saveSetting(folder, &format!("{}.m3u", playlist.name), &formatSongs(&playlist.songs))
}

pub fn renamePlaylist(folder: &Path, name: &str, new_name: &str) -> io::Result<()> {
	fs::rename(
		folder.join(format!("{name}.m3u")),
		folder.join(format!("{new_name}.m3u")),
	)?;
	File::open(folder)?.sync_all()
}

pub fn deletePlaylist(folder: &Path, name: &str) -> io::Result<()> {
	fs::remove_file(folder.join(format!("{name}.m3u")))?;
	File::open(folder)?.sync_all()
}

// The name is also the name of the file
pub fn cleanName(text: &str) -> Option<String> {
	let text: String = text
		.chars()
		.filter(|letter| !letter.is_control())
		.map(|letter| if letter == '/' { '-' } else { letter })
		.collect();
	let text = text.trim_start_matches(|letter: char| letter == '.' || letter.is_whitespace());
	let name: String = text.chars().take(NAME_LIMIT).collect();
	let name = name.trim_end();
	(!name.is_empty()).then(|| name.to_string())
}

fn formatSongs(songs: &[SavedSong]) -> String {
	let mut lines = vec!["#EXTM3U".to_string()];
	for song in songs {
		let title = if song.artist.is_empty() {
			song.title.clone()
		} else {
			format!("{} - {}", song.artist, song.title)
		};
		// Other programs read EXTINF, but it does not say where the artist ends
		for (tag, value) in [
			("EXTINF", format!("{},{title}", song.seconds)),
			("EXTART", song.artist.clone()),
			("EXTALB", song.album.clone()),
		] {
			if !value.is_empty() {
				lines.push(format!("#{tag}:{}", value.replace(char::is_control, " ")));
			}
		}
		lines.push(song.file.clone());
	}
	lines.join("\n")
}

fn parseSongs(text: &str) -> Vec<SavedSong> {
	let mut songs = Vec::new();
	let mut song = SavedSong::default();
	for line in text.lines() {
		if let Some(details) = line.strip_prefix("#EXTINF:") {
			let (seconds, title) = details.split_once(',').unwrap_or((details, ""));
			song.seconds = seconds.trim().parse().unwrap_or(0);
			song.title = title.to_string();
		} else if let Some(artist) = line.strip_prefix("#EXTART:") {
			song.artist = artist.to_string();
		} else if let Some(album) = line.strip_prefix("#EXTALB:") {
			song.album = album.to_string();
		} else if !line.is_empty() && !line.starts_with('#') {
			let start = format!("{} - ", song.artist);
			if let Some(title) = song.title.strip_prefix(&start) {
				song.title = title.to_string();
			}
			song.file = line.to_string();
			songs.push(std::mem::take(&mut song));
		}
	}
	songs
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn savesAndLoadsPlaylists() {
		let folder = std::env::temp_dir().join(format!("hi-pi-playlists-{}", std::process::id()));
		assert!(loadPlaylists(&folder).is_empty());
		let playlist = Playlist {
			name: "Rock - \"Live\" é".into(),
			songs: vec![
				SavedSong {
					file: "USB/one - two.mp3".into(),
					title: "One - Two".into(),
					artist: "A - B".into(),
					album: "First, Second".into(),
					seconds: 292,
				},
				SavedSong {
					file: "USB/untagged.mp3".into(),
					title: "untagged".into(),
					..Default::default()
				},
			],
		};
		savePlaylist(&folder, &playlist).unwrap();
		savePlaylist(&folder, &Playlist::new("another")).unwrap();
		assert_eq!(loadPlaylists(&folder), [Playlist::new("another"), playlist.clone()]);
		renamePlaylist(&folder, "another", "Another").unwrap();
		assert_eq!(loadPlaylists(&folder), [Playlist::new("Another"), playlist.clone()]);
		deletePlaylist(&folder, "Another").unwrap();
		assert_eq!(loadPlaylists(&folder), [playlist]);
		fs::remove_dir_all(&folder).unwrap();
	}

	#[test]
	fn readsPlainPlaylists() {
		let songs = parseSongs("USB/one.mp3\r\n\n# note\nNetwork/two.mp3");
		let files: Vec<_> = songs.iter().map(|song| song.file.as_str()).collect();
		assert_eq!(files, ["USB/one.mp3", "Network/two.mp3"]);
	}

	#[test]
	fn makesSafeFileNames() {
		assert_eq!(cleanName("  AC/DC\n "), Some("AC-DC".into()));
		assert_eq!(cleanName("../../etc"), Some("-..-etc".into()));
		assert_eq!(cleanName(" .. "), None);
		assert_eq!(cleanName(&"é".repeat(100)).unwrap().chars().count(), NAME_LIMIT);
	}
}
