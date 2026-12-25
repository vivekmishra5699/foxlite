//! What any web page can hand the app's JSON parser: every web view has
//! wry's `ipc` message handler, and Tauri parses what comes in before it
//! looks at who sent it. In a file of its own because the failure is not a
//! panic but the end of the process (RUSTSEC-2026-0650: serde_json before
//! 1.0.157).

/// JSON in a string in JSON, `layers` deep. serde_json takes this key for a
/// sign of its own that more JSON follows in the string, and used to start
/// counting the depth from zero there.
fn nested(layers: usize) -> String {
    let mut json = "1".to_string();
    for _ in 0..layers {
        let text = format!("{}{json}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        json = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }
    json
}

#[test]
fn a_page_cannot_overflow_the_stack() {
    let message = format!(r#"{{"cmd":"x","payload":{}}}"#, nested(400));
    // As much stack as the main thread has, which is where Tauri does this.
    let parsed = std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || serde_json::from_str::<serde_json::Value>(&message).is_ok())
        .unwrap()
        .join();
    // A value or an error, both are fine: an overflow never gets here.
    assert!(parsed.is_ok());
}
