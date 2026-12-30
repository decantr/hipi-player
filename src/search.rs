use std::cmp::Reverse;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

const SHORTEST_TYPO: usize = 4;
const LONG_WORD: usize = 8;

pub struct Query {
	words: Vec<String>,
	joined: String,
	allows_typos: bool,
}

impl Query {
	pub fn new(text: &str, allows_typos: bool) -> Self {
		let words = splitWords(text);
		Query {
			joined: words.concat(),
			words,
			allows_typos,
		}
	}
}

struct Field {
	words: Vec<String>,
	joined: String,
}

struct Entry<T> {
	item: T,
	fields: Vec<Field>,
}

pub struct Index<T> {
	entries: Vec<Entry<T>>,
}

impl<T: Clone> Index<T> {
	// The first text is the title, and a match in an earlier text ranks higher
	pub fn new(items: impl IntoIterator<Item = (T, Vec<String>)>) -> Self {
		let entries = items.into_iter().map(|(item, texts)| Entry {
			item,
			fields: texts.iter().map(|text| readField(text)).collect(),
		});
		Index {
			entries: entries.collect(),
		}
	}

	pub fn find(&self, query: &Query) -> Vec<T> {
		if query.words.is_empty() {
			return Vec::new();
		}
		let mut found: Vec<_> = self
			.entries
			.iter()
			.filter_map(|entry| rankEntry(entry, query).map(|rank| (rank, entry)))
			.collect();
		found.sort_by_key(|(rank, _)| *rank);
		found.into_iter().map(|(_, entry)| entry.item.clone()).collect()
	}
}

fn rankEntry<'a, T>(entry: &'a Entry<T>, query: &Query) -> Option<(Reverse<bool>, usize, usize, &'a str)> {
	let title = entry.fields.first()?;
	let mut cost = 0;
	for word in &query.words {
		let costs = entry.fields.iter().enumerate().filter_map(|(position, field)| {
			let quality = rankWord(word, field, query.allows_typos)?;
			Some(quality * entry.fields.len() + position)
		});
		cost += costs.min()?;
	}
	let is_whole_title = title.joined == query.joined;
	Some((Reverse(is_whole_title), cost, title.words.len(), &title.joined))
}

fn rankWord(word: &str, field: &Field, allows_typos: bool) -> Option<usize> {
	let isInside = |other: &String| other.contains(word);
	if field.words.iter().any(|other| other == word) {
		Some(0)
	} else if field.words.iter().any(|other| other.starts_with(word)) {
		Some(1)
	} else if field.words.iter().any(isInside) || (word.len() >= SHORTEST_TYPO && isInside(&field.joined)) {
		Some(2)
	} else if allows_typos && field.words.iter().any(|other| isNear(word, other)) {
		Some(3)
	} else {
		None
	}
}

fn readField(text: &str) -> Field {
	let words = splitWords(text);
	Field {
		joined: words.concat(),
		words,
	}
}

fn splitWords(text: &str) -> Vec<String> {
	let plain: String = text
		.nfkd()
		.filter(|letter| !is_combining_mark(*letter) && !matches!(letter, '\'' | '’'))
		.flat_map(char::to_lowercase)
		.collect();
	let words: Vec<_> = plain
		.split(|letter: char| !letter.is_alphanumeric())
		.filter(|word| !word.is_empty())
		.map(str::to_string)
		.collect();
	if words.is_empty() {
		// Some names have no letters, such as the band !!!
		return plain.split_whitespace().map(str::to_string).collect();
	}
	words
}

fn isNear(word: &str, other: &str) -> bool {
	let word: Vec<char> = word.chars().collect();
	let other: Vec<char> = other.chars().collect();
	if word.len() < SHORTEST_TYPO || other.len() < SHORTEST_TYPO {
		return false;
	}
	let limit = if word.len() < LONG_WORD { 1 } else { 2 };
	word.len() <= other.len() + limit && countTypos(&word, &other) <= limit
}

// Compares with the start of the other word, because people see results before they finish typing
fn countTypos(word: &[char], other: &[char]) -> usize {
	let mut before_last: Vec<usize> = Vec::new();
	let mut last: Vec<usize> = (0..=other.len()).collect();
	for row in 1..=word.len() {
		let mut current = vec![row];
		for column in 1..=other.len() {
			let is_different = word[row - 1] != other[column - 1];
			let mut typos = (last[column - 1] + usize::from(is_different))
				.min(last[column] + 1)
				.min(current[column - 1] + 1);
			let is_swapped =
				row > 1 && column > 1 && word[row - 1] == other[column - 2] && word[row - 2] == other[column - 1];
			if is_swapped {
				typos = typos.min(before_last[column - 2] + 1);
			}
			current.push(typos);
		}
		before_last = std::mem::replace(&mut last, current);
	}
	last.into_iter().min().unwrap_or(word.len())
}

#[cfg(test)]
mod tests {
	use super::*;

	fn find(songs: &[[&'static str; 3]], text: &str, allows_typos: bool) -> Vec<&'static str> {
		let index = Index::new(songs.iter().map(|song| (song[0], song.map(str::to_string).to_vec())));
		index.find(&Query::new(text, allows_typos))
	}

	#[test]
	fn putsTheBestMatchFirst() {
		let songs = [
			["Rock Me", "Someone", "Help"],
			["Yelphelper", "Someone", ""],
			["Helpless", "Someone", ""],
			["Help Me Now", "Someone", ""],
			["Yes", "Help", ""],
			["Help", "Someone", ""],
			["Help Yourself", "Someone", ""],
		];
		assert_eq!(
			find(&songs, "help", false),
			[
				"Help",
				"Help Yourself",
				"Help Me Now",
				"Yes",
				"Rock Me",
				"Helpless",
				"Yelphelper"
			]
		);
		let walls = [["Wall the", "", ""], ["The Wall", "", ""]];
		assert_eq!(find(&walls, "the wall", false), ["The Wall", "Wall the"]);
		assert_eq!(find(&walls, "wall the", false), ["Wall the", "The Wall"]);
	}

	#[test]
	fn needsEveryWordInAnyField() {
		let songs = [["Help", "The Beatles", "Help"], ["Help", "Bananarama", ""]];
		assert_eq!(find(&songs, "BEATLES help", false).len(), 1);
		assert!(find(&songs, "beatles yesterday", false).is_empty());
		assert!(find(&songs, " ", true).is_empty());
	}

	#[test]
	fn ignoresAccentsAndPunctuation() {
		assert_eq!(splitWords("Motörhead: Don't, don’t"), ["motorhead", "dont", "dont"]);
		let songs = [
			["Déjà Vu", "Beyoncé", ""],
			["Don't Stop", "AC/DC", ""],
			["Heart", "!!!", ""],
			["Halo", "Someone", ""],
		];
		for (text, title) in [
			("beyonce deja", "Déjà Vu"),
			("BEYONCÉ", "Déjà Vu"),
			("dont", "Don't Stop"),
			("don’t", "Don't Stop"),
			("acdc", "Don't Stop"),
			("ac/dc", "Don't Stop"),
			("!!!", "Heart"),
		] {
			assert_eq!(find(&songs, text, false), [title], "{text}");
		}
		assert!(find(&songs, "tst", false).is_empty());
		assert!(find(&songs, "pd", false).is_empty());
		assert!(find(&[["Blue Bird", "", ""]], "eb", false).is_empty());
	}

	#[test]
	fn findsWordsWithTypos() {
		let songs = [["Help", "The Beatles", ""], ["Rhapsody", "Queen", ""]];
		for (text, title) in [
			("beetles", "Help"),
			("beetl", "Help"),
			("beatlse", "Help"),
			("baetles", "Help"),
			("beatless", "Help"),
			("betles", "Help"),
			("rapsodhy", "Rhapsody"),
			("quene", "Rhapsody"),
		] {
			assert!(find(&songs, text, false).is_empty(), "{text}");
			assert_eq!(find(&songs, text, true), [title], "{text}");
		}
		for text in ["bootles", "then", "thx", "quack", "rxpxoxy"] {
			assert!(find(&songs, text, true).is_empty(), "{text}");
		}
	}

	#[test]
	fn putsTyposLast() {
		let songs = [["Beetle", "", ""], ["Someone", "Beatles", ""]];
		assert_eq!(find(&songs, "beatle", true), ["Someone", "Beetle"]);
	}
}
