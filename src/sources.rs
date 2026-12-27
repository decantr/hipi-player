use crate::config::Source;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::Path;

// An empty folder is a mount point with nothing mounted
fn isAvailable(path: &Path) -> bool {
	fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some())
}

pub fn listAvailable(sources: &[Source]) -> Vec<String> {
	sources
		.iter()
		.filter(|source| isAvailable(&source.path))
		.map(|source| source.name.clone())
		.collect()
}

pub fn linkSources(music_dir: &Path, sources: &[Source], available: &[String]) -> io::Result<()> {
	fs::create_dir_all(music_dir)?;
	for entry in fs::read_dir(music_dir)? {
		let path = entry?.path();
		if path.is_symlink() {
			fs::remove_file(path)?;
		}
	}
	for source in sources.iter().filter(|source| available.contains(&source.name)) {
		symlink(&source.path, music_dir.join(&source.name))?;
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn linksOnlyAvailableSources() {
		let folder = std::env::temp_dir().join(format!("hi-pi-sources-{}", std::process::id()));
		let music_dir = folder.join("music");
		let sources = ["full", "empty", "missing"].map(|name| Source {
			name: name.into(),
			path: folder.join(name),
		});
		fs::create_dir_all(folder.join("full")).unwrap();
		fs::create_dir_all(folder.join("empty")).unwrap();
		fs::write(folder.join("full/song.mp3"), "").unwrap();

		let available = listAvailable(&sources);
		assert_eq!(available, ["full"]);
		linkSources(&music_dir, &sources, &available).unwrap();
		assert!(music_dir.join("full/song.mp3").exists());
		linkSources(&music_dir, &sources, &[]).unwrap();
		assert_eq!(fs::read_dir(&music_dir).unwrap().count(), 0);
		assert!(folder.join("full/song.mp3").exists());
		fs::remove_dir_all(&folder).unwrap();
	}
}
