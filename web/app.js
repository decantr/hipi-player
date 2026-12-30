"use strict";

const POLL_INTERVAL = 1000;
const SEARCH_DELAY = 250;
const MATCH_LIMIT = 20;
const SHORTCUTS = ["all", "favourites"];

const find = (id) => document.getElementById(id);
const tabs = [...document.querySelectorAll("[data-tab]")];

let state = {};
let library = { genres: [], artists: [], albums: [] };
let upcoming = { songs: [] };
let tab = "genres";
let songs = [];
let search_text = "";
let search_state = "";
let search_timer;
let poll_timer;

async function ask(path, body) {
	const options = body && {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(body),
	};
	const response = await fetch(path, { ...options, signal: AbortSignal.timeout(8000) });
	if (!response.ok) {
		throw new Error(`${path} answered ${response.status}`);
	}
	return response.status === 204 ? null : response.json();
}

async function send(command, details) {
	try {
		await ask("/api/command", { command, ...details });
	} catch (error) {
		console.warn(error);
	}
	poll();
}

async function poll() {
	clearTimeout(poll_timer);
	try {
		const new_state = await ask("/api/state");
		if (new_state.library_version !== library.version) {
			library = await ask("/api/library");
			state = new_state;
			showResults();
		}
		if (new_state.upcoming_version !== upcoming.version) {
			upcoming = await ask("/api/upcoming");
			find("upcoming-songs").replaceChildren(...upcoming.songs.map(buildUpcomingRow));
		}
		const has_new_selection = !isSame(state.selection, new_state.selection);
		state = new_state;
		if (has_new_selection) {
			showResults();
		}
		showPlaying();
		showNotice(state.notice || (state.is_scanning ? "Looking for new music…" : ""));
	} catch (error) {
		console.warn(error);
		showNotice("Can't reach hi-pi. Trying again…");
	}
	clearTimeout(poll_timer);
	if (!document.hidden) {
		poll_timer = setTimeout(poll, POLL_INTERVAL);
	}
}

function isSame(first, second) {
	return JSON.stringify(first) === JSON.stringify(second);
}

function setIcon(element, name) {
	element.style.setProperty("--icon", `url("/icons/${name}.svg")`);
}

function setText(id, text) {
	if (find(id).textContent !== text) {
		find(id).textContent = text;
	}
}

function formatTime(seconds) {
	return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

function showNotice(text) {
	setText("notice", text);
	find("notice").hidden = !text;
}

function showPlaying() {
	const has_song = Boolean(state.file);
	const has_controls = has_song && !state.is_airplay;
	setText("collection", state.is_airplay ? "AirPlay" : state.collection || "");
	setText("title", has_song ? state.title : "Nothing is playing");
	setText("artist", state.artist);
	setText("album", state.album);
	setText("mini-title", state.title);
	setText("mini-artist", state.artist);
	setText("elapsed", formatTime(state.elapsed));
	setText("duration", formatTime(state.duration));
	find("bar").value = state.duration ? Math.min(1, state.elapsed / state.duration) : 0;
	find("mini").hidden = !has_song;
	find("mini-play").hidden = !has_controls;
	find("marks").hidden = !has_controls;
	find("controls").hidden = !has_controls;
	find("progress").hidden = !has_song;
	find("upcoming").hidden = !has_controls || !upcoming.songs.length;
	find("stop-airplay").hidden = !state.is_airplay;

	find("source").hidden = !state.source;
	if (state.source) {
		setIcon(find("source"), state.source);
		find("source").ariaLabel = state.source === "nas" ? "From the network" : "From the USB drive";
	}
	find("favourite").ariaPressed = String(state.is_favourite);
	setIcon(find("favourite").firstElementChild, state.is_favourite ? "heart" : "heart-outline");
	for (const icon of document.querySelectorAll(".play-icon")) {
		setIcon(icon, state.is_playing ? "pause" : "play");
		icon.parentElement.ariaLabel = state.is_playing ? "Pause" : "Play";
	}

	const image = find("cover-image");
	const address = state.has_cover ? `/api/cover?v=${state.cover_version}` : "";
	if (image.dataset.address !== address) {
		image.dataset.address = address;
		image.hidden = !address;
		if (address) {
			image.src = address;
		}
	}
}

function buildRow(item, play) {
	const row = document.createElement("button");
	row.type = "button";
	row.className = "row";
	const names = document.createElement("div");
	const title = document.createElement("strong");
	title.textContent = item.title;
	names.append(title);
	if (item.artist) {
		const artist = document.createElement("span");
		artist.textContent = item.artist;
		names.append(artist);
	}
	row.append(names);
	if (item.song_count) {
		const count = document.createElement("small");
		count.textContent = item.song_count;
		row.append(count);
	}
	if (item.selection && isSame(item.selection, state.selection)) {
		row.classList.add("current");
	}
	row.addEventListener("click", () => {
		play();
		document.body.classList.add("shows-playing");
	});
	return row;
}

function buildMusicRow(item) {
	return buildRow(item, () => send("play", { selection: item.selection }));
}

function buildSongRow(song) {
	return buildRow(song, () => send("play_file", { file: song.file }));
}

function buildUpcomingRow(song) {
	return buildRow(song, () => {
		send("play_song", { id: song.id });
		find("playing").scrollTop = 0;
	});
}

function buildMessage(text) {
	const message = document.createElement("p");
	message.textContent = text;
	return message;
}

function buildSearchMessage() {
	if (search_state !== "searching") {
		return search_state === "failed" ? [buildMessage("Could not search the songs")] : [];
	}
	const message = buildMessage("Searching songs…");
	message.className = "searching";
	const spinner = document.createElement("i");
	spinner.className = "icon";
	setIcon(spinner, "spinner");
	message.prepend(spinner);
	return [message];
}

function isShortcut(item) {
	return SHORTCUTS.includes(item.selection.kind);
}

function buildSection(name, rows) {
	const heading = document.createElement("h2");
	heading.textContent = name;
	return rows.length ? [heading, ...rows] : [];
}

function findMatches(items) {
	const words = search_text.toLowerCase().split(/\s+/);
	const isMatch = (item) => {
		const text = `${item.title} ${item.artist}`.toLowerCase();
		return words.every((word) => text.includes(word));
	};
	return items.filter(isMatch).slice(0, MATCH_LIMIT).map(buildMusicRow);
}

function showResults() {
	for (const button of tabs) {
		button.ariaCurrent = String(button.dataset.tab === tab);
	}
	find("tabs").hidden = Boolean(search_text);
	find("shortcuts").replaceChildren(...library.genres.filter(isShortcut).map(buildMusicRow));
	const lists = { ...library, genres: library.genres.filter((item) => !isShortcut(item)) };
	const rows = search_text
		? [
			...buildSection("Artists", findMatches(lists.artists)),
			...buildSection("Albums", findMatches(lists.albums)),
			...buildSection("Genres", findMatches(lists.genres)),
			...buildSection("Songs", songs.map(buildSongRow)),
			...buildSearchMessage(),
		]
		: lists[tab].map(buildMusicRow);
	const empty_text = search_text ? "Nothing found" : "No music found";
	find("results").replaceChildren(...(rows.length ? rows : [buildMessage(empty_text)]));
}

async function searchSongs() {
	const text = search_text;
	let found = [];
	let new_state = "";
	try {
		found = await ask("/api/search", { text });
	} catch (error) {
		console.warn(error);
		new_state = "failed";
	}
	if (text === search_text) {
		songs = found;
		search_state = new_state;
		showResults();
	}
}

find("search").addEventListener("input", (event) => {
	search_text = event.target.value.trim();
	songs = [];
	search_state = search_text ? "searching" : "";
	clearTimeout(search_timer);
	if (search_text) {
		search_timer = setTimeout(searchSongs, SEARCH_DELAY);
	}
	showResults();
	find("library").scrollTop = 0;
});

for (const button of tabs) {
	button.addEventListener("click", () => {
		tab = button.dataset.tab;
		showResults();
		find("library").scrollTop = 0;
	});
}

for (const button of document.querySelectorAll("[data-command]")) {
	button.addEventListener("click", () => send(button.dataset.command));
}

for (const icon of document.querySelectorAll("[data-icon]")) {
	setIcon(icon, icon.dataset.icon);
}

find("favourite").addEventListener("click", () => send("toggle_favourite", { file: state.file }));
find("open").addEventListener("click", () => document.body.classList.add("shows-playing"));
find("close").addEventListener("click", () => document.body.classList.remove("shows-playing"));
find("cover-image").addEventListener("error", (event) => {
	event.target.hidden = true;
});
document.addEventListener("visibilitychange", () => {
	if (!document.hidden) {
		poll();
	}
});

showResults();
poll();
