//! `gentle-browser`: how agents drive pages in the app's browser. The shim
//! runs `gentle-shell-gpui --browser …`; this process hands the operation to
//! the running app and prints its JSON answer.

use gentle_core::browser::{parse_args, reads_stdin};

use crate::platform::instance;

/// `gentle-shell-gpui --browser <args>`: the exit code (1 for an error the
/// app answered, 2 for bad arguments, 124 for a timeout).
pub fn run(mut args: Vec<String>) -> i32 {
    // `--json -`: an op too long for one argument (a file's content; Linux
    // stops at 128 KiB) comes on stdin.
    if reads_stdin(&args)
        && let Err(err) = std::io::read_to_string(std::io::stdin()).map(|json| args[1] = json)
    {
        eprintln!("gentle-browser: can't read stdin: {err}");
        return 2;
    }
    let mut op = match parse_args(&args) {
        Ok(op) => op,
        Err(usage) => {
            eprintln!("{usage}");
            return 2;
        }
    };
    if let Ok(here) = std::env::current_dir()
        && let Err(err) = op.resolve_paths(&here)
    {
        eprintln!("gentle-browser: {err}");
        return 2;
    }
    let Ok(value) = serde_json::to_value(&op) else {
        return 2;
    };
    let wait = gentle_core::browser::answer_within(&value);
    let answer = match instance::browser(&value, wait) {
        Ok(answer) => answer,
        Err(message) => {
            eprintln!("gentle-browser: {message}");
            return 1;
        }
    };
    println!("{answer}");
    match answer["error"]["kind"].as_str() {
        None => 0,
        Some("timeout") => 124,
        Some(_) => 1,
    }
}
