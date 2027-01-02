//! `gentle-browser upload` (Linux): clicking the target tells which file input
//! asks for files, and the page script puts them in that very input. No
//! chooser opens, so no other input can get them. What may be sent is
//! `gentle_core::browser`.

use std::fs;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use gentle_core::browser::{
    Target, UploadFile, check_chooser, check_upload, error, ok, site_script,
};
use gpui_kit::*;
use serde_json::{Value, json};

use super::WebSurface;
use super::automation::{EVAL, SCRIPT, as_text, call, evaluate, next_id, started};

/// Most bytes handed to the page at once, so a large file doesn't become one
/// huge script.
const PART: u64 = 4 << 20;

/// Bytes read to tell a file's type.
const HEAD: u64 = 4 << 10;

/// A file ready to send: what the input checks of it, and its content.
struct Prepared {
    name: String,
    mime: Option<String>,
    content: Box<dyn std::io::Read + Send>,
}

/// The type of the file `name` that starts with `head`: an extension alone can
/// belong to several types (`.png` is also an animated PNG).
fn mime_of(name: &str, head: &[u8]) -> Option<String> {
    let (kind, _) = gtk::gio::content_type_guess(Some(name), head);
    gtk::gio::content_type_get_mime_type(&kind)
        .map(|mime| mime.to_string())
        // What GIO makes of an empty file whose extension doesn't tell.
        .filter(|mime| mime != "application/x-zerosize")
}

/// Check and open every file before the page is touched.
fn prepare(files: Vec<UploadFile>) -> Result<Vec<Prepared>, Value> {
    check_upload(&files).map_err(|(kind, message)| error(kind, message))?;
    files
        .into_iter()
        .map(|file| {
            let (name, mut content): (_, Box<dyn std::io::Read + Send>) = match file {
                UploadFile::Path(path) => {
                    let bad = |why: &str| error("bad_file", format!("{path}: {why}"));
                    if !Path::new(&path).is_absolute() {
                        return Err(bad("not an absolute path"));
                    }
                    // Without waiting for a pipe's other end, and checked once
                    // open, so what was checked is what is sent.
                    let file = fs::File::options()
                        .read(true)
                        .custom_flags(libc::O_NONBLOCK)
                        .open(&path)
                        .map_err(|e| bad(&e.to_string()))?;
                    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
                        return Err(bad("not a regular file"));
                    }
                    let name = Path::new(&path)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (name, Box::new(file))
                }
                UploadFile::Content { name, mut base64 } => {
                    base64.retain(|c| !c.is_ascii_whitespace());
                    let bytes = STANDARD
                        .decode(base64)
                        .map_err(|e| error("bad_content", format!("{name}: {e}")))?;
                    (name, Box::new(std::io::Cursor::new(bytes)))
                }
            };
            let mut head = Vec::new();
            content
                .by_ref()
                .take(HEAD)
                .read_to_end(&mut head)
                .map_err(|e| error("bad_file", format!("{name}: {e}")))?;
            Ok(Prepared {
                mime: mime_of(&name, &head),
                name,
                content: Box::new(std::io::Cursor::new(head).chain(content)),
            })
        })
        .collect()
}

/// The page is still the agent's since `drive`.
pub(super) fn still_driven(surface: &WebSurface, drive: Option<u64>) -> Result<(), Value> {
    if drive.is_none() || surface.drive() != drive {
        return Err(error("released", "the page was handed back to the user"));
    }
    Ok(())
}

/// The page is still the agent's since `drive` and there is time left.
fn may_go_on(
    surface: &Entity<WebSurface>,
    drive: Option<u64>,
    deadline: Instant,
    cx: &AsyncWindowContext,
) -> Result<(), Value> {
    surface.read_with(cx, |s, _| still_driven(s, drive))?;
    if Instant::now() > deadline {
        return Err(error("timeout", "the operation didn't finish in time"));
    }
    Ok(())
}

/// What `work` gives, unless `deadline` comes first: a network drive that
/// stopped answering would hold the operation for good.
async fn in_time<T>(
    work: impl Future<Output = T>,
    deadline: Instant,
    executor: &BackgroundExecutor,
) -> Result<T, Value> {
    let timer = executor.timer(deadline.saturating_duration_since(Instant::now()));
    smol::future::or(async { Some(work.await) }, async {
        timer.await;
        None
    })
    .await
    .ok_or_else(|| error("timeout", "the files couldn't be read in time"))
}

/// Give `files` to the file input that clicking `target` asks for, while the
/// page is still the agent's since `drive`.
pub(super) async fn upload(
    surface: &Entity<WebSurface>,
    drive: Option<u64>,
    target: String,
    files: Vec<UploadFile>,
    deadline: Instant,
    cx: &mut AsyncWindowContext,
) -> Result<Value, Value> {
    // Reading the files can take long, and the page may leave meanwhile: they
    // are for the one that was there when they were asked for.
    let page = call(surface, "uploadPage", json!([]), deadline, cx).await?["ok"].take();
    // Away from the window: a file on a network that is down can take long.
    let files = cx
        .background_executor()
        .spawn(async move { prepare(files) });
    let files = in_time(files, deadline, cx.background_executor()).await??;
    may_go_on(surface, drive, deadline, cx)?;
    let token = next_id();
    let args = json!([token, page["page"], Target::parse(&target).to_json()]);
    let input = call(surface, "upload", args, deadline, cx).await?["ok"].take();
    let offered: Vec<_> = files
        .iter()
        .map(|file| (file.name.clone(), file.mime.clone()))
        .collect();
    let site = page["site"].as_str().unwrap_or_default();
    let multiple = input["multiple"].as_bool().unwrap_or(false);
    check_chooser(&offered, multiple, input["accept"].as_str().unwrap_or(""))
        .map_err(|(kind, message)| error(kind, message))?;

    for (index, mut file) in files.into_iter().enumerate() {
        let mut first = true;
        loop {
            let read = cx.background_executor().spawn(async move {
                let mut content = file.content;
                let mut part = Vec::new();
                let read = content.by_ref().take(PART).read_to_end(&mut part);
                (content, read.map(|_| part))
            });
            let (content, part) = in_time(read, deadline, cx.background_executor()).await?;
            file.content = content;
            let part = part.map_err(|e| error("bad_file", format!("{}: {e}", file.name)))?;
            // An empty file is still sent, as one empty part.
            if part.is_empty() && !first {
                break;
            }
            first = false;
            may_go_on(surface, drive, deadline, cx)?;
            let part = STANDARD.encode(part);
            let args = json!([
                token,
                index,
                file.name,
                file.mime.as_deref().unwrap_or(""),
                part
            ]);
            let id = next_id();
            let script = site_script(site, &id, "uploadPart", &args);
            started(surface, &id, &script, deadline, cx).await?;
        }
    }

    // Nothing runs between this check and the script that fills the input, and
    // the page isn't handed back until that script ran or can't any more.
    may_go_on(surface, drive, deadline, cx)?;
    let (_giving, given) = async_channel::bounded(1);
    surface.update(cx, |surface, _| surface.set_giving(given));
    let page = give(surface, &token, deadline, cx).await?;
    let names: Vec<_> = offered.into_iter().map(|(name, _)| name).collect();
    let mut done = json!({ "done": true, "files": names });
    done["url"] = page["url"].clone();
    done["title"] = page["title"].clone();
    Ok(ok(done))
}

/// Have the page put the files it holds for `token` in the input: its state
/// then. Only its own answer counts as done.
async fn give(
    surface: &Entity<WebSurface>,
    token: &str,
    deadline: Instant,
    cx: &mut AsyncWindowContext,
) -> Result<Value, Value> {
    let left = deadline.saturating_duration_since(Instant::now());
    let until = SystemTime::now() + left.min(EVAL - Duration::from_secs(1));
    let until = until
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let script = format!("{SCRIPT};\nwindow.__gentleBrowser.give({token:?}, {until})");
    let raw = match evaluate(surface, &script, cx).await {
        Err(answer) if answer["error"]["kind"] == "closed" => return Err(answer),
        raw => raw.unwrap_or_default(),
    };
    let mut answer: Value = serde_json::from_str(&as_text(&raw)).unwrap_or_default();
    if answer["ok"].is_object() {
        Ok(answer["ok"].take())
    } else if answer["error"].is_object() {
        Err(answer)
    } else {
        let message = "the page didn't say whether its input got the files; look at it";
        Err(error("unconfirmed", message))
    }
}

#[cfg(test)]
mod tests {
    // Named: `super::*` would bring GPUI's `test` macro over the standard one.
    use super::{Duration, Instant, STANDARD, UploadFile, in_time, prepare};
    use base64::Engine as _;
    use gpui_kit::TestAppContext;
    use std::io::Read as _;

    #[test]
    fn content_is_decoded_with_its_name_and_type() {
        let mut files = prepare(vec![UploadFile::Content {
            name: "a.csv".into(),
            base64: "aG\nk=".into(),
        }])
        .unwrap_or_else(|answer| panic!("{answer}"));
        let mut content = Vec::new();
        files[0].content.read_to_end(&mut content).unwrap();
        assert_eq!(content, b"hi");
        assert_eq!(files[0].name, "a.csv");
        assert_eq!(files[0].mime.as_deref(), Some("text/csv"));
        assert_eq!(super::mime_of("a.unknown-kind", b""), None);
        let bad = UploadFile::Content {
            name: "a".into(),
            base64: "%%".into(),
        };
        let answer = prepare(vec![bad]).err().unwrap();
        assert_eq!(answer["error"]["kind"], "bad_content");
    }

    /// `.png` alone could also be an animated PNG, and `.json` or `.html`
    /// share their extension with other types: GIO has to see the content.
    #[test]
    fn a_shared_extension_gets_its_type_from_the_content() {
        let png = STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")
            .unwrap();
        // Longer than what is read for the type, to see that nothing is lost.
        let json = format!("{{\"a\": \"{}\"}}", "b".repeat(10_000)).into_bytes();
        for (name, sent, mime) in [
            ("a.png", png, "image/png"),
            ("a.json", json, "application/json"),
        ] {
            let path = std::env::temp_dir().join(format!("upload-{}-{name}", std::process::id()));
            std::fs::write(&path, &sent).unwrap();
            let files = prepare(vec![
                UploadFile::Path(path.to_str().unwrap().into()),
                UploadFile::Content {
                    name: name.into(),
                    base64: STANDARD.encode(&sent),
                },
            ]);
            std::fs::remove_file(&path).unwrap();
            for mut file in files.unwrap_or_else(|answer| panic!("{answer}")) {
                assert_eq!(file.mime.as_deref(), Some(mime), "{}", file.name);
                let mut content = Vec::new();
                file.content.read_to_end(&mut content).unwrap();
                assert!(content == sent, "{} changed", file.name);
            }
        }
    }

    #[gpui_kit::gpui::test]
    async fn a_read_that_never_ends_stops_at_the_deadline(cx: &mut TestAppContext) {
        let executor = cx.executor();
        let deadline = Instant::now() + Duration::from_secs(60);
        let read = cx.spawn({
            let executor = executor.clone();
            async move |_| in_time(std::future::pending::<()>(), deadline, &executor).await
        });
        cx.run_until_parked();
        assert!(!read.is_ready());
        executor.advance_clock(Duration::from_secs(61));
        assert_eq!(read.await.unwrap_err()["error"]["kind"], "timeout");
    }

    #[test]
    fn a_path_must_be_a_readable_file() {
        for path in ["relative.txt", "/nonexistent/a.txt", "/tmp"] {
            let answer = prepare(vec![UploadFile::Path(path.into())]).err().unwrap();
            assert_eq!(answer["error"]["kind"], "bad_file", "{path}: {answer}");
        }
    }
}
