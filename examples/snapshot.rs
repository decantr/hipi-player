use slint::{ComponentHandle, Image, ModelRc, TimerMode, VecModel};
use std::cell::Cell;
use std::path::Path;
use std::time::Duration;

slint::include_modules!();

const PAGES: [(Page, MusicTab, &str); 12] = [
	(Page::Music, MusicTab::Genres, "genres"),
	(Page::Music, MusicTab::Artists, "artists"),
	(Page::Music, MusicTab::Albums, "albums"),
	(Page::Music, MusicTab::Playlists, "playlists"),
	(Page::Music, MusicTab::Genres, "home"),
	(Page::Music, MusicTab::Albums, "home-albums"),
	(Page::Playing, MusicTab::Genres, "playing"),
	(Page::Playing, MusicTab::Genres, "airplay"),
	(Page::Upcoming, MusicTab::Genres, "upcoming"),
	(Page::Settings, MusicTab::Genres, "settings"),
	(Page::Music, MusicTab::Genres, "scanning"),
	(Page::Music, MusicTab::Genres, "empty"),
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let folder = std::env::args().nth(1).ok_or("usage: snapshot <folder> [cover]")?;
	let app = App::new()?;
	if let Some(cover) = std::env::args().nth(2) {
		app.set_cover(Image::load_from_path(Path::new(&cover)).map_err(|_| "could not load the cover")?);
		app.set_has_cover(true);
	}
	let names = [
		"Ambient",
		"Drum & Bass",
		"Electronic",
		"Hip-Hop",
		"Jazz",
		"Rock",
		"Soul",
		"Unsorted",
	];
	let build = |kind, (title, artist): (&str, &str), song_count| MusicItem {
		kind,
		name: title.into(),
		artist: artist.into(),
		title: title.into(),
		song_count,
		cover: app.get_cover(),
		has_cover: app.get_has_cover() && title != "Third Stage",
	};
	app.set_genres(ModelRc::new(VecModel::from_iter(
		names
			.iter()
			.zip(1..)
			.map(|(name, index)| build(MusicKind::Genre, (name, ""), 12 * index)),
	)));
	app.set_all_music_count(3026);
	app.set_favourites_count(8);
	let playlists = [("Party", 42), ("Road Trip", 118), ("Not Filled Yet", 0)];
	app.set_playlists(ModelRc::new(VecModel::from_iter(
		playlists.map(|(name, song_count)| build(MusicKind::Playlist, (name, ""), song_count)),
	)));
	let artists = [
		"AC/DC",
		"Boston",
		"Eddie Money",
		"Led Zeppelin",
		"Low Pass Filter",
		"Unknown Artist",
	];
	app.set_artists(ModelRc::new(VecModel::from_iter(
		artists
			.iter()
			.zip(1..)
			.map(|(name, index)| build(MusicKind::Artist, (name, ""), 3 * index)),
	)));
	let albums = [
		("A Very Long Album Name That Does Not Fit", "Low Pass Filter"),
		("Back in Black", "AC/DC"),
		("Led Zeppelin II", "Led Zeppelin"),
		("Third Stage", "Boston"),
	];
	app.set_albums(ModelRc::new(VecModel::from_iter(
		albums.map(|album| build(MusicKind::Album, album, 0)),
	)));
	app.set_current_music(build(MusicKind::Genre, ("Jazz", ""), 0));
	app.set_dacs(ModelRc::new(VecModel::from_iter([
		DacItem {
			id: "Audio".into(),
			name: "Fosi".into(),
			is_current: true,
		},
		DacItem {
			id: "PS100".into(),
			name: "SMSL PS100".into(),
			is_current: false,
		},
	])));
	let songs = [
		("Night Drive", "Low Pass Filter"),
		(
			"A Much Longer Title That Does Not Fit On One Line Of The List",
			"Someone",
		),
		("Untagged Song", ""),
		("Blue Room", "The Quiet Four"),
	];
	app.set_upcoming(ModelRc::new(VecModel::from_iter(songs.map(|(title, artist)| {
		UpcomingItem {
			id: "".into(),
			title: title.into(),
			artist: artist.into(),
			cover: app.get_cover(),
			has_cover: app.get_has_cover() && !artist.is_empty(),
			..Default::default()
		}
	}))));
	app.set_clock("17:05".into());
	app.set_uptime("Up 3d 4h".into());
	app.set_dac_name("Fosi".into());
	app.set_has_song(true);
	app.set_is_playing(true);
	app.set_is_favourite(true);
	app.set_song_title("A Much Longer Title That Needs More Than One Line".into());
	app.set_song_artist("Low Pass Filter".into());
	app.set_song_album("A Very Long Album Name That Does Not Fit".into());
	app.set_is_network_song(true);
	app.set_elapsed(83);
	app.set_duration(245);

	let step = Cell::new(0);
	let timer = slint::Timer::default();
	let weak_app = app.as_weak();
	timer.start(TimerMode::Repeated, Duration::from_millis(900), move || {
		let app = weak_app.unwrap();
		let index = step.get();
		if index > 0 {
			let pixels = app.window().take_snapshot().expect("the window should render");
			let path = Path::new(&folder).join(format!("{}.png", PAGES[index - 1].2));
			image::save_buffer(
				path,
				pixels.as_bytes(),
				pixels.width(),
				pixels.height(),
				image::ColorType::Rgba8,
			)
			.expect("the snapshot should be saved");
		}
		match PAGES.get(index) {
			Some((page, tab, name)) => {
				app.set_is_airplay(*name == "airplay");
				app.set_has_source(*name != "airplay");
				app.set_has_airplay(*name == "airplay");
				app.set_has_network(*name != "settings");
				app.set_sources(ModelRc::new(VecModel::from_iter([false, true].map(|is_network| {
					SourceItem {
						is_network,
						is_available: *name != "settings" && (*name != "genres" || !is_network),
					}
				}))));
				app.set_has_tailscale(*name != "settings");
				app.set_uses_home(name.starts_with("home"));
				app.set_is_at_home(*name == "home");
				app.set_page(*page);
				app.set_tab(*tab);
				if matches!(*name, "scanning" | "empty") {
					app.set_genres(ModelRc::default());
					app.set_all_music_count(0);
					app.set_favourites_count(0);
					app.set_has_song(false);
					app.set_is_scanning(*name == "scanning");
				}
				if *page == Page::Settings {
					app.set_switching_to("PS100".into());
				}
			}
			None => slint::quit_event_loop().expect("the event loop should stop"),
		}
		step.set(index + 1);
	});
	app.run()?;
	Ok(())
}
