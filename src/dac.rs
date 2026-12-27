use std::fs;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq)]
pub struct Card {
	pub id: String,
	pub name: String,
	pub is_usb: bool,
}

pub fn listCards(asound: &Path) -> Vec<Card> {
	let text = fs::read_to_string(asound.join("cards")).unwrap_or_default();
	text.lines()
		.filter_map(|line| {
			let (_, rest) = line.split_once('[')?;
			let (id, rest) = rest.split_once(']')?;
			let id = id.trim().to_string();
			let name = rest
				.split_once(" - ")
				.map_or(id.clone(), |(_, name)| name.trim().to_string());
			let is_usb = asound.join(&id).join("usbid").exists();
			Some(Card { id, name, is_usb })
		})
		.filter(|card| !card.id.starts_with("vc4hdmi"))
		.collect()
}

pub fn chooseCard<'a>(cards: &'a [Card], picked: Option<&str>, preferred: &[String]) -> Option<&'a Card> {
	// The headphone socket always looks connected, so only a person can choose it
	let usb_cards = || cards.iter().filter(|card| card.is_usb);
	cards
		.iter()
		.find(|card| Some(card.id.as_str()) == picked)
		.or_else(|| preferred.iter().find_map(|id| usb_cards().find(|card| card.id == *id)))
		.or_else(|| usb_cards().next())
}

// 0 dB, not 100%: some DACs report a range that goes above 0 dB and would add gain
pub const DEFAULT_LEVEL: &str = "0dB";

pub fn setLevel(id: &str, level: &str) {
	let controls = match Command::new("amixer").args(["-c", id, "scontrols"]).output() {
		Ok(output) => readControls(&String::from_utf8_lossy(&output.stdout)),
		Err(error) => {
			eprintln!("!! could not run amixer: {error}");
			return;
		}
	};
	for control in controls {
		let result = Command::new("amixer")
			.args(["-q", "-c", id, "sset", &control, "playback", level, "unmute"])
			.status();
		if !result.is_ok_and(|status| status.success()) {
			eprintln!("!! could not set {control} on {id} to {level}");
		}
	}
}

fn readControls(text: &str) -> Vec<String> {
	text.lines()
		.filter_map(|line| line.strip_prefix("Simple mixer control "))
		.filter(|control| !control.contains("Mic") && !control.contains("Capture"))
		.map(str::to_string)
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn card(id: &str, is_usb: bool) -> Card {
		Card {
			id: id.into(),
			name: id.into(),
			is_usb,
		}
	}

	#[test]
	fn readsCardList() {
		let folder = std::env::temp_dir().join(format!("hi-pi-cards-{}", std::process::id()));
		fs::create_dir_all(folder.join("Audio")).unwrap();
		fs::write(folder.join("Audio/usbid"), "262a:9113").unwrap();
		fs::write(
			folder.join("cards"),
			" 0 [Headphones     ]: bcm2835_headpho - bcm2835 Headphones\n                      bcm2835 Headphones\n 1 [vc4hdmi        ]: vc4-hdmi - vc4-hdmi\n                      vc4-hdmi\n 2 [Audio          ]: USB-Audio - SA9123 USB Audio\n                      SA9123 at usb\n",
		)
		.unwrap();
		let cards = listCards(&folder);
		fs::remove_dir_all(&folder).unwrap();
		assert_eq!(cards.len(), 2);
		assert!(!cards[0].is_usb);
		assert_eq!(
			cards[1],
			Card {
				id: "Audio".into(),
				name: "SA9123 USB Audio".into(),
				is_usb: true
			}
		);
	}

	#[test]
	fn skipsMicrophoneControls() {
		let text = "Simple mixer control 'PCM',0\nSimple mixer control 'Mic',0\nSimple mixer control 'Capture',0\n";
		assert_eq!(readControls(text), ["'PCM',0"]);
	}

	#[test]
	fn choosesInOrder() {
		let cards = [
			card("Headphones", false),
			card("New", true),
			card("PS100", true),
			card("Audio", true),
		];
		let preferred = ["Headphones", "Audio", "PS100"].map(str::to_string);
		let chosen = |cards: &[Card], picked| chooseCard(cards, picked, &preferred).map(|card| card.id.clone());
		assert_eq!(chosen(&cards, Some("PS100")).as_deref(), Some("PS100"));
		assert_eq!(chosen(&cards, Some("Missing")).as_deref(), Some("Audio"));
		assert_eq!(chosen(&cards[..3], None).as_deref(), Some("PS100"));
		assert_eq!(chosen(&cards[..2], None).as_deref(), Some("New"));
		assert_eq!(chosen(&cards[..1], None), None);
		assert_eq!(chosen(&cards[..1], Some("Headphones")).as_deref(), Some("Headphones"));
	}
}
