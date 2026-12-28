use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_millis(500);
const REQUEST: &[u8] = b"GET /localapi/v0/status?peers=false HTTP/1.0\r\nHost: local-tailscaled.sock\r\n\r\n";

pub fn isOnline(socket: &Path) -> bool {
	readStatus(socket).is_ok_and(|status| hasConnection(&status))
}

fn readStatus(socket: &Path) -> std::io::Result<String> {
	let mut stream = UnixStream::connect(socket)?;
	stream.set_read_timeout(Some(TIMEOUT))?;
	stream.set_write_timeout(Some(TIMEOUT))?;
	stream.write_all(REQUEST)?;
	let mut status = String::new();
	stream.read_to_string(&mut status)?;
	Ok(status)
}

// Tailscale can be running and still have no connection
fn hasConnection(status: &str) -> bool {
	let status: String = status.split_whitespace().collect();
	status.contains("\"BackendState\":\"Running\"") && status.contains("\"Online\":true")
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn needsARunningAndConnectedTailscale() {
		let status = |state: &str, online: bool| {
			format!("{{\n\t\"BackendState\": \"{state}\",\n\t\"Self\": {{\n\t\t\"Online\": {online}\n\t}}\n}}")
		};
		assert!(hasConnection(&status("Running", true)));
		assert!(!hasConnection(&status("Running", false)));
		assert!(!hasConnection(&status("NeedsLogin", true)));
		assert!(!isOnline(Path::new("/no/such/socket")));
	}
}
