use slint::{ComponentHandle, Image, ModelRc, TimerMode, VecModel};
use std::cell::Cell;
use std::path::Path;
use std::time::Duration;

slint::include_modules!();

const PAGES: [(Page, &str); 4] = [
	(Page::Genres, "genres"),
	(Page::Playing, "playing"),
	(Page::Upcoming, "upcoming"),
	(Page::Settings, "settings"),
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let folder = std::env::args().nth(1).ok_or("usage: snapshot <folder> [cover]")?;
	let app = App::new()?;
	let names = [
		"All Music",
		"Ambient",
		"Drum & Bass",
		"Electronic",
		"Hip-Hop",
		"Jazz",
		"Rock",
		"Soul",
		"Unsorted",
	];
	app.set_genres(ModelRc::new(VecModel::from_iter(names.iter().enumerate().map(
		|(index, name)| GenreItem {
			title: (*name).into(),
			song_count: 12 * (index as i32 + 1),
			kind: GenreKind::Tagged,
		},
	))));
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
		}
	}))));
	app.set_clock("17:05".into());
	app.set_uptime("Up 3d 4h".into());
	app.set_dac_name("Fosi".into());
	app.set_source_names("USB".into());
	app.set_has_network(true);
	app.set_has_song(true);
	app.set_is_playing(true);
	app.set_song_title("A Much Longer Title That Needs More Than One Line".into());
	app.set_song_artist("Low Pass Filter".into());
	app.set_song_genre("Jazz".into());
	app.set_elapsed(83);
	app.set_duration(245);
	if let Some(cover) = std::env::args().nth(2) {
		app.set_cover(Image::load_from_path(Path::new(&cover)).map_err(|_| "could not load the cover")?);
		app.set_has_cover(true);
	}

	let step = Cell::new(0);
	let timer = slint::Timer::default();
	let weak_app = app.as_weak();
	timer.start(TimerMode::Repeated, Duration::from_millis(900), move || {
		let app = weak_app.unwrap();
		let index = step.get();
		if index > 0 {
			let pixels = app.window().take_snapshot().expect("the window should render");
			let path = Path::new(&folder).join(format!("{}.png", PAGES[index - 1].1));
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
			Some((page, _)) => {
				app.set_page(*page);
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
