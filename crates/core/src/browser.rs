//! Agents driving the in-app browser, after Tern's `tern browser`: the
//! operations a `gentle-browser` command (or the `browser` tool) asks for,
//! how its command line reads, how a target names an element, and which
//! website-data profile a page uses. The app runs them in the page; this
//! module only reads and words them.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Convert page CSS pixels to the native view's screen units, including zoom.
pub fn cursor_point(
    captured: [f64; 4],
    current: [f64; 4],
    [x, y, width, height]: [f64; 4],
) -> Option<(f64, f64)> {
    if captured != current {
        return None;
    }
    let [left, top, w, h] = captured;
    if !(0.0..width).contains(&x) || !(0.0..height).contains(&y) || w <= 0. || h <= 0. {
        return None;
    }
    Some((left + (x / width) * w, top + (y / height) * h))
}

#[test]
fn browser_cursor_skips_a_view_resized_while_waiting_for_the_action() {
    let captured = [0., 0., 800., 600.];
    let resized = [0., 0., 1200., 600.];
    let point = [100., 100., 800., 600.];
    assert_eq!(cursor_point(captured, captured, point), Some((100., 100.)));
    assert_eq!(cursor_point(captured, resized, point), None);
}

#[test]
fn cursor_maps_zoomed_viewports_but_never_points_outside_the_page() {
    let screen = [-820., 120., 800., 600.];
    assert_eq!(
        cursor_point(screen, screen, [100., 150., 400., 300.]),
        Some((-620., 420.))
    );
    for input in [
        [400., 0., 400., 300.],
        [-1., 2., 400., 300.],
        [0., 0., 0., 1.],
        [f64::NAN, 1., 400., 300.],
    ] {
        assert_eq!(cursor_point(screen, screen, input), None);
    }
}

/// What one `gentle-browser` call asks the app's browser to do. `tab` names
/// a page by the name it was opened with (or its number).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Open `url` in a card named `name` (or show/navigate the one that has
    /// that name). `show: false` keeps it out of sight but live.
    Open {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        profile: Option<String>,
        #[serde(default = "yes")]
        show: bool,
    },
    /// Every page open in the window, the user's too.
    Tabs,
    Goto {
        tab: String,
        url: String,
    },
    Back {
        tab: String,
    },
    Forward {
        tab: String,
    },
    Reload {
        tab: String,
    },
    /// URL, title and whether it is still loading.
    State {
        tab: String,
    },
    /// Run JavaScript (an expression, or statements with `return`); the
    /// answer is its value, awaited, as JSON.
    Eval {
        tab: String,
        js: String,
    },
    /// The page as an outline of elements with refs (`e12`) `act` takes.
    Snapshot {
        tab: String,
        #[serde(default)]
        root: Option<String>,
        #[serde(default)]
        text: bool,
        #[serde(default)]
        nodes: Option<usize>,
    },
    /// Do something to the element `target` names (see [`Target`]).
    Act {
        tab: String,
        action: Action,
        #[serde(default)]
        target: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        dy: Option<f64>,
    },
    /// Wait until `target` shows (or is gone, with `gone`), up to `timeout`
    /// seconds.
    Wait {
        tab: String,
        target: String,
        #[serde(default)]
        gone: bool,
        #[serde(default)]
        timeout: Option<f64>,
    },
    /// Give `files` to the file chooser a click on `target` opens (the input
    /// or the button that opens it). No window shows.
    Upload {
        tab: String,
        target: String,
        files: Vec<UploadFile>,
    },
    /// A PNG of what the page shows; the answer names the file.
    Screenshot {
        tab: String,
    },
    /// Wait for the user to click an element; the answer is its ref.
    Pick {
        tab: String,
    },
    Close {
        tab: String,
    },
    /// Hand the page back to the user: the agent stops driving it.
    Release {
        tab: String,
    },
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Click,
    /// Replace an input's value with `text`.
    Fill,
    /// Type `text` where the focus is (or into `target`).
    Type,
    /// Press keys: `Enter`, `Tab`, `Meta+a`.
    Press,
    /// Choose the option whose value or label is `text`.
    Select,
    Check,
    Uncheck,
    Hover,
    Focus,
    /// Scroll the page, or `target`, by `dy` px (600 by default).
    Scroll,
}

impl Op {
    /// The page the op works on; `None` for `open` and `tabs`.
    pub fn tab(&self) -> Option<&str> {
        match self {
            Op::Open { .. } | Op::Tabs => None,
            Op::Goto { tab, .. }
            | Op::Back { tab }
            | Op::Forward { tab }
            | Op::Reload { tab }
            | Op::State { tab }
            | Op::Eval { tab, .. }
            | Op::Snapshot { tab, .. }
            | Op::Act { tab, .. }
            | Op::Wait { tab, .. }
            | Op::Upload { tab, .. }
            | Op::Screenshot { tab }
            | Op::Pick { tab }
            | Op::Close { tab }
            | Op::Release { tab } => Some(tab),
        }
    }

    /// Ops that only read the page don't mark it as driven by the agent, nor
    /// does an upload where it is unsupported.
    pub fn drives(&self) -> bool {
        let reads = matches!(
            self,
            Op::Tabs
                | Op::State { .. }
                | Op::Snapshot { .. }
                | Op::Screenshot { .. }
                | Op::Release { .. }
        );
        !reads && (cfg!(target_os = "linux") || !matches!(self, Op::Upload { .. }))
    }

    /// Make an upload's relative paths absolute from `base`, the folder the
    /// command ran in (the app runs in another one). A path that isn't UTF-8
    /// is refused: close to it, it could name another file.
    pub fn resolve_paths(&mut self, base: &std::path::Path) -> Result<(), String> {
        if let Op::Upload { files, .. } = self {
            for file in files {
                if let UploadFile::Path(path) = file {
                    let full = base.join(&*path).into_os_string();
                    *path = full
                        .into_string()
                        .map_err(|full| format!("{full:?}: the path isn't UTF-8"))?;
                }
            }
        }
        Ok(())
    }

    /// How long the app may take to answer, in seconds.
    /// Keep under [`PARKED_PAGE_IDLE`].
    pub fn timeout(&self) -> f64 {
        match self {
            Op::Pick { .. } => 300.,
            Op::Wait { timeout, .. } => timeout.unwrap_or(10.).clamp(0.1, 120.) + 5.,
            Op::Open { .. } | Op::Goto { .. } => 60.,
            _ => 30.,
        }
    }
}

/// The answer the command prints: `{"ok": …}` or `{"error": {kind, message}}`.
pub fn ok(value: Value) -> Value {
    json!({ "ok": value })
}

pub fn error(kind: &str, message: impl Into<String>) -> Value {
    json!({ "error": { "kind": kind, "message": message.into() } })
}

/// How long a page an agent drives stays running out of sight after its
/// last operation. Past this its web process ends (it can grow to gigabytes)
/// and the next operation starts the page again at its address. Longer than
/// any operation's [`answer_within`], so no running operation loses its page.
pub const PARKED_PAGE_IDLE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// How long to wait for the app's answer to `op` (JSON as sent): the op's
/// own time plus a margin, or 35 s for one that doesn't parse.
pub fn answer_within(op: &Value) -> std::time::Duration {
    let secs = serde_json::from_value::<Op>(op.clone()).map_or(30., |op| op.timeout());
    std::time::Duration::from_secs_f64(secs + 5.)
}

/// The script that starts a page-side operation `name` with `args`; its
/// answer is polled with [`take_script`].
pub fn run_script(id: &str, name: &str, args: &Value) -> String {
    format!(
        "window.__gentleBrowser.run({}, {}, {})",
        Value::from(id),
        Value::from(name),
        args
    )
}

/// [`run_script`] for file content, meant for `site` only (its origin, or its
/// address when it has none). The page may have gone elsewhere since: then
/// nothing on it sees `args`, whatever it did to the page script, and the
/// operation fails with the upload's token missing.
pub fn site_script(site: &str, id: &str, name: &str, args: &Value) -> String {
    format!(
        "(location.origin === \"null\" ? location.href : location.origin) === {} ? {} : {}",
        Value::from(site),
        run_script(id, name, args),
        run_script(id, name, &json!([]))
    )
}

/// The script that starts the agent's own JavaScript: an expression, or
/// statements that `return` the answer. It is written into the app's script
/// rather than handed to `eval`, which a page's CSP may forbid.
pub fn eval_script(id: &str, js: &str) -> String {
    let has_return = js
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
        .any(|word| word == "return");
    let body = if has_return {
        js.to_string()
    } else {
        format!("return ({}\n);", js.trim().trim_end_matches(';'))
    };
    format!(
        "window.__gentleBrowser.start({}, async () => {{\n{body}\n}})",
        Value::from(id)
    )
}

/// The script that reads operation `id`'s answer: `""` while it runs,
/// `"__gone__"` once the page it ran in navigated away.
pub fn take_script(id: &str) -> String {
    format!(
        "window.__gentleBrowser ? window.__gentleBrowser.take({}) : \"__gone__\"",
        Value::from(id)
    )
}

// ── Uploads ─────────────────────────────────────────────────────────────────

/// One file of an upload: a path on the app's machine, or, for an agent on
/// another one, its name and base64 content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum UploadFile {
    Path(String),
    Content { name: String, base64: String },
}

/// Most bytes of file content one upload may carry as base64. Files given by
/// path aren't limited.
pub const UPLOAD_LIMIT: usize = 32 << 20;

/// A name sent with content: one file's, never a way out of its folder.
pub fn valid_file_name(name: &str) -> bool {
    !name.is_empty() && name != "." && !name.contains("..") && !name.contains(['/', '\\', '\0'])
}

/// What an upload's arguments alone can be refused for, as the answer's
/// `(kind, message)`: no files, a bad name, too much content.
pub fn check_upload(files: &[UploadFile]) -> Result<(), (&'static str, String)> {
    if files.is_empty() {
        return Err(("bad_op", "upload needs at least one file".into()));
    }
    let mut bytes = 0;
    for file in files {
        let UploadFile::Content { name, base64 } = file else {
            continue;
        };
        if !valid_file_name(name) {
            return Err(("bad_name", format!("not a file name: {name:?}")));
        }
        let digits = base64
            .bytes()
            .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
            .count();
        bytes += digits * 3 / 4;
    }
    if bytes > UPLOAD_LIMIT {
        return Err((
            "too_large",
            format!(
                "content is limited to {} MiB per upload; give a path instead",
                UPLOAD_LIMIT >> 20
            ),
        ));
    }
    Ok(())
}

/// Whether `part` can be a MIME type's or subtype's name (RFC 6838).
fn mime_part(part: &str) -> bool {
    let letter = |b: u8| b.is_ascii_alphanumeric() || b"!#$&+-.^_".contains(&b);
    !part.is_empty() && part.bytes().all(letter)
}

/// Whether an input's `accept` attribute allows a file called `name` whose
/// MIME type is `mime`. Nothing usable in it allows every file.
pub fn accepts(accept: &str, name: &str, mime: Option<&str>) -> bool {
    let name = name.to_lowercase();
    let mime = mime.map(str::to_lowercase);
    let mut restricted = false;
    for token in accept.split(',').map(|t| t.trim().to_lowercase()) {
        let allowed = if token == "*/*" {
            true
        } else if token.starts_with('.') && token.len() > 1 {
            name.ends_with(&token)
        } else {
            match token.split_once('/') {
                Some((family, "*")) if mime_part(family) => mime
                    .as_deref()
                    .and_then(|m| m.split_once('/'))
                    .is_some_and(|(of, _)| of == family),
                Some((family, kind)) if mime_part(family) && mime_part(kind) => {
                    mime.as_deref() == Some(token.as_str())
                }
                _ => continue,
            }
        };
        if allowed {
            return true;
        }
        restricted = true;
    }
    !restricted
}

/// Whether a chooser with `multiple` and `accept` may take `files`
/// (`(name, MIME type)`).
pub fn check_chooser(
    files: &[(String, Option<String>)],
    multiple: bool,
    accept: &str,
) -> Result<(), (&'static str, String)> {
    if files.len() > 1 && !multiple {
        return Err(("not_multiple", "the input takes one file".into()));
    }
    match files
        .iter()
        .find(|(name, mime)| !accepts(accept, name, mime.as_deref()))
    {
        Some((name, _)) => Err((
            "not_accepted",
            format!("the input accepts {accept:?}, not {name:?}"),
        )),
        None => Ok(()),
    }
}

/// Who answers a page's own file choosers: the web view's window on a page
/// the user drives; on one an agent drives they are cancelled, since nobody
/// may be there to answer.
#[derive(Debug, Default)]
pub struct ChooserGate {
    pub driven: bool,
    blocked: u64,
}

impl ChooserGate {
    /// The page asks for a chooser: whether to cancel it.
    pub fn cancels(&mut self) -> bool {
        self.blocked += u64::from(self.driven);
        self.driven
    }

    /// How many were cancelled.
    pub fn blocked(&self) -> u64 {
        self.blocked
    }
}

// ── Targets ─────────────────────────────────────────────────────────────────

/// How a target names an element, after Puppeteer's selectors: a snapshot
/// ref (`e12`, `@e12`), `text/Sign in` (the smallest visible element whose
/// text contains it), `aria/Search` (a role-bearing element whose accessible
/// name contains it, optionally `aria/button/Search`), `xpath/…`, else CSS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Ref(String),
    Text(String),
    Aria { role: Option<String>, name: String },
    XPath(String),
    Css(String),
}

impl Target {
    pub fn parse(raw: &str) -> Target {
        let raw = raw.trim();
        if let Some(rest) = raw.strip_prefix("text/") {
            return Target::Text(rest.to_string());
        }
        if let Some(rest) = raw.strip_prefix("aria/") {
            const ROLES: &[&str] = &[
                "button",
                "link",
                "textbox",
                "checkbox",
                "radio",
                "combobox",
                "listbox",
                "option",
                "menuitem",
                "tab",
                "heading",
                "img",
                "searchbox",
                "switch",
            ];
            return match rest.split_once('/') {
                Some((role, name)) if ROLES.contains(&role) => Target::Aria {
                    role: Some(role.to_string()),
                    name: name.to_string(),
                },
                _ => Target::Aria {
                    role: None,
                    name: rest.to_string(),
                },
            };
        }
        if let Some(rest) = raw.strip_prefix("xpath/") {
            return Target::XPath(rest.to_string());
        }
        let bare = raw.strip_prefix('@').unwrap_or(raw);
        if bare.len() > 1 && bare.starts_with('e') && bare[1..].bytes().all(|b| b.is_ascii_digit())
        {
            return Target::Ref(bare.to_string());
        }
        Target::Css(raw.to_string())
    }

    /// The target as the page script's `find` reads it.
    pub fn to_json(&self) -> Value {
        match self {
            Target::Ref(r) => json!({ "ref": r }),
            Target::Text(t) => json!({ "text": t }),
            Target::Aria { role, name } => json!({ "aria": name, "role": role }),
            Target::XPath(x) => json!({ "xpath": x }),
            Target::Css(c) => json!({ "css": c }),
        }
    }
}

// ── User agent ──────────────────────────────────────────────────────────────

/// The user agent `url` needs instead of WebKitGTK's `own`: Safari's on a
/// Mac, the same engine. outlook.live.com answers WebKitGTK's with
/// `OwaBasicUnsupportedException`. WebKit does this itself for Outlook's work
/// addresses, not for this one (https://bugs.webkit.org/show_bug.cgi?id=336888).
pub fn safari_user_agent(url: &str, own: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    if url.host_str() != Some("outlook.live.com") {
        return None;
    }
    let (before, rest) = own.split_once('(')?;
    let (_, after) = rest.split_once(')')?;
    Some(format!("{before}(Macintosh; Intel Mac OS X 10_15){after}"))
}

// ── Profiles ────────────────────────────────────────────────────────────────

/// Where a page keeps its cookies, storage and caches.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Profile {
    /// One store for every page that doesn't ask for another (the user's).
    Shared,
    /// One per repository: the pages of agents working in it.
    Repository(String),
    /// One per agent conversation.
    Session(String),
    /// The agents' own store, apart from the user's: the default for pages
    /// an agent opens.
    Agent,
    /// Nothing kept: gone when the page closes.
    Private,
    /// One the user named.
    Named(String),
}

impl Profile {
    /// `shared`, `agent`, `private`, `repo:<path>`, `session:<id>`, else a
    /// name of the user's.
    pub fn parse(raw: &str) -> Profile {
        let raw = raw.trim();
        match raw.to_ascii_lowercase().as_str() {
            "" | "shared" => Profile::Shared,
            "agent" | "script" => Profile::Agent,
            "private" | "incognito" => Profile::Private,
            _ => {
                if let Some(path) = raw.strip_prefix("repo:") {
                    Profile::Repository(path.to_string())
                } else if let Some(id) = raw.strip_prefix("session:") {
                    Profile::Session(id.to_string())
                } else {
                    Profile::Named(raw.to_string())
                }
            }
        }
    }

    /// The text [`Profile::parse`] reads back.
    pub fn key(&self) -> String {
        match self {
            Profile::Shared => "shared".into(),
            Profile::Agent => "agent".into(),
            Profile::Private => "private".into(),
            Profile::Repository(path) => format!("repo:{path}"),
            Profile::Session(id) => format!("session:{id}"),
            Profile::Named(name) => name.clone(),
        }
    }

    /// The app's name for this kind of store. A store the user named is
    /// still a profile; what they called it is [`Profile::name_part`].
    pub fn label_key(&self) -> &'static str {
        match self {
            Profile::Shared => "browser.profile.shared",
            Profile::Agent => "browser.profile.agent",
            Profile::Private => "browser.profile.private",
            Profile::Repository(_) => "browser.profile.repository",
            Profile::Session(_) => "browser.profile.session",
            Profile::Named(_) => "browser.profile.named",
        }
    }

    /// The part of the name the user owns: a repository's folder, a
    /// session's id, the name they gave a profile. `None` for the kinds the
    /// app names itself.
    pub fn name_part(&self) -> Option<String> {
        let leaf = |path: &str| {
            path.trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(path)
                .to_string()
        };
        match self {
            Profile::Shared | Profile::Agent | Profile::Private => None,
            Profile::Repository(path) => Some(leaf(path)),
            Profile::Session(id) => Some(id.chars().take(8).collect()),
            Profile::Named(name) => Some(name.clone()),
        }
    }

    /// Keeps nothing on disk.
    pub fn is_private(&self) -> bool {
        *self == Profile::Private
    }

    /// The default store: the one every page used before profiles.
    pub fn is_shared(&self) -> bool {
        *self == Profile::Shared
    }

    /// A folder name for the store: readable, file-system safe, and unique
    /// per profile (a hash of its key follows the readable part).
    pub fn folder(&self) -> String {
        let mut out = String::new();
        for ch in self.key().chars() {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                out.push(ch.to_ascii_lowercase());
            } else if !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
        }
        let readable: String = out.trim_end_matches('_').chars().take(40).collect();
        let hash = format!("{:08x}", fnv(self.key().as_bytes(), 0) as u32);
        if readable.is_empty() {
            hash
        } else {
            format!("{readable}-{hash}")
        }
    }

    /// A stable 16-byte identifier for the store (WebKit's data stores are
    /// named by one).
    pub fn store_id(&self) -> [u8; 16] {
        let key = self.key();
        let mut id = [0u8; 16];
        id[..8].copy_from_slice(&fnv(key.as_bytes(), 0).to_le_bytes());
        id[8..].copy_from_slice(&fnv(key.as_bytes(), 0x9e37_79b9_7f4a_7c15).to_le_bytes());
        id
    }
}

/// What the toasts take from a native page's window, as `[x, y, width,
/// height]` in the window's own physical pixels. `view` is that window in the
/// app window's physical pixels; each toast is `[left, top, right, bottom]`
/// in logical pixels, rounded outwards at `scale` and clamped to the view.
pub fn toast_holes(view: [i32; 4], toasts: &[[f32; 4]], scale: f32) -> Vec<[i32; 4]> {
    let [x, y, width, height] = view;
    toasts
        .iter()
        .filter_map(|[left, top, right, bottom]| {
            let left = (((left * scale).floor() as i32) - x).clamp(0, width);
            let top = (((top * scale).floor() as i32) - y).clamp(0, height);
            let right = (((right * scale).ceil() as i32) - x).clamp(0, width);
            let bottom = (((bottom * scale).ceil() as i32) - y).clamp(0, height);
            (right > left && bottom > top).then_some([left, top, right - left, bottom - top])
        })
        .collect()
}

/// FNV-1a, 64 bits, with `seed` mixed into the offset basis.
fn fnv(bytes: &[u8], seed: u64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325 ^ seed;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

// ── How browser cards open ──────────────────────────────────────────────────

/// Key of the app's `settings.json` for [`CardLayout`].
pub const LAYOUT_KEY: &str = "browserCard";

/// How the app's browser cards open, as the user last left them: docked as
/// a column at the window's right or floating, the docked column's width
/// and a floating card's size (logical px). The window keeps them inside
/// itself when it lays the cards out.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CardLayout {
    pub docked: bool,
    pub dock_width: f32,
    pub width: f32,
    pub height: f32,
}

impl Default for CardLayout {
    fn default() -> Self {
        Self {
            docked: false,
            dock_width: 480.,
            width: 560.,
            height: 380.,
        }
    }
}

impl CardLayout {
    /// The saved layout; a missing, broken or nonsensical size (not a
    /// positive number) takes its default.
    pub fn from_json(value: &Value) -> Self {
        let saved: Self = serde_json::from_value(value.clone()).unwrap_or_default();
        let fallback = Self::default();
        let size = |value: f32, default: f32| {
            if value.is_finite() && value > 0. {
                value
            } else {
                default
            }
        };
        Self {
            docked: saved.docked,
            dock_width: size(saved.dock_width, fallback.dock_width),
            width: size(saved.width, fallback.width),
            height: size(saved.height, fallback.height),
        }
    }

    pub fn to_json(self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

// ── The command line ────────────────────────────────────────────────────────

pub const USAGE: &str = "\
gentle-browser: drive a page in the Gentle Shell app's browser

  gentle-browser open <url> [--name N] [--profile P] [--hidden]
  gentle-browser tabs
  gentle-browser goto <tab> <url>         back|forward|reload|state|close|release <tab>
  gentle-browser snapshot <tab> [--text] [--root <target>] [--nodes N]
  gentle-browser click|hover|focus|check|uncheck <tab> <target>
  gentle-browser fill <tab> <target> <text>      type <tab> [<target>] <text>
  gentle-browser select <tab> <target> <option>  press <tab> <keys>   (Enter, Meta+a)
  gentle-browser scroll <tab> [<target>] [--dy PX]
  gentle-browser wait <tab> <target> [--gone] [--timeout S]
  gentle-browser eval <tab> <js>          screenshot <tab>      pick <tab>
  gentle-browser upload <tab> <target> <file>...   the file input, or what opens it (Linux)
  gentle-browser --json '<op>'            any op as JSON (--json - reads it from stdin)
  upload as JSON also takes content: {\"op\":\"upload\",\"tab\":…,\"target\":…,\"files\":[{\"name\":…,\"base64\":…}]}
  (32 MiB per upload; paths aren't limited)

Targets: a snapshot ref (e12), text/<text>, aria/[role/]<name>, xpath/<path>, or CSS.
Profiles: agent (default for agents), shared, private, repo:<path>, session:<id>, or a name.
Answers {\"ok\": …} or {\"error\": {\"kind\", \"message\"}} (exit 1).";

/// The whole command is `--json -`: its operation comes on stdin. Inside a
/// longer command nothing waits for stdin: [`parse_args`] judges those words.
pub fn reads_stdin(args: &[String]) -> bool {
    args == ["--json", "-"]
}

/// The op in `gentle-browser`'s arguments.
pub fn parse_args(args: &[String]) -> Result<Op, String> {
    let mut words: Vec<&str> = Vec::new();
    let mut flags: Vec<(&str, Option<&str>)> = Vec::new();
    let valued = [
        "--name",
        "--profile",
        "--root",
        "--nodes",
        "--dy",
        "--timeout",
        "--json",
    ];
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        // An upload takes no options: a file may be called `--notes.txt`.
        if words.first() == Some(&"upload") {
            words.push(arg);
            i += 1;
        } else if valued.contains(&arg) {
            flags.push((arg, args.get(i + 1).map(String::as_str)));
            i += 2;
        } else if arg.starts_with("--") && arg.len() > 2 {
            flags.push((arg, None));
            i += 1;
        } else {
            words.push(arg);
            i += 1;
        }
    }
    let flag = |name: &str| flags.iter().find(|(f, _)| *f == name).and_then(|(_, v)| *v);
    let has = |name: &str| flags.iter().any(|(f, _)| *f == name);
    if let Some(json) = flag("--json") {
        return serde_json::from_str(json).map_err(|e| format!("--json: {e}"));
    }
    let usage = || USAGE.to_string();
    let word = |n: usize| words.get(n).copied().ok_or_else(usage);
    let tab = || word(1).map(str::to_string);
    let number = |name: &str| -> Result<Option<f64>, String> {
        flag(name)
            .map(|v| {
                v.parse::<f64>()
                    .map_err(|_| format!("{name} takes a number"))
            })
            .transpose()
    };
    let act =
        |action: Action, target: Option<String>, text: Option<String>| -> Result<Op, String> {
            Ok(Op::Act {
                tab: tab()?,
                action,
                target,
                text,
                dy: number("--dy")?,
            })
        };
    let rest = |from: usize| (words.len() > from).then(|| words[from..].join(" "));
    match word(0)? {
        "open" => Ok(Op::Open {
            name: flag("--name").map(str::to_string),
            url: words.get(1).map(|u| u.to_string()),
            profile: flag("--profile").map(str::to_string),
            show: !has("--hidden"),
        }),
        "tabs" => Ok(Op::Tabs),
        "goto" => Ok(Op::Goto {
            tab: tab()?,
            url: word(2)?.to_string(),
        }),
        "back" => Ok(Op::Back { tab: tab()? }),
        "forward" => Ok(Op::Forward { tab: tab()? }),
        "reload" => Ok(Op::Reload { tab: tab()? }),
        "state" => Ok(Op::State { tab: tab()? }),
        "close" => Ok(Op::Close { tab: tab()? }),
        "release" => Ok(Op::Release { tab: tab()? }),
        "screenshot" => Ok(Op::Screenshot { tab: tab()? }),
        "pick" => Ok(Op::Pick { tab: tab()? }),
        "eval" => Ok(Op::Eval {
            tab: tab()?,
            js: rest(2).ok_or_else(usage)?,
        }),
        "snapshot" => Ok(Op::Snapshot {
            tab: tab()?,
            root: flag("--root").map(str::to_string),
            text: has("--text"),
            nodes: number("--nodes")?.map(|n| n.max(1.) as usize),
        }),
        "wait" => Ok(Op::Wait {
            tab: tab()?,
            target: rest(2).ok_or_else(usage)?,
            gone: has("--gone"),
            timeout: number("--timeout")?,
        }),
        "upload" => Ok(Op::Upload {
            tab: tab()?,
            target: word(2)?.to_string(),
            files: words
                .get(3..)
                .filter(|files| !files.is_empty())
                .ok_or_else(usage)?
                .iter()
                .map(|file| UploadFile::Path(file.to_string()))
                .collect(),
        }),
        "click" => act(Action::Click, Some(rest(2).ok_or_else(usage)?), None),
        "hover" => act(Action::Hover, Some(rest(2).ok_or_else(usage)?), None),
        "focus" => act(Action::Focus, Some(rest(2).ok_or_else(usage)?), None),
        "check" => act(Action::Check, Some(rest(2).ok_or_else(usage)?), None),
        "uncheck" => act(Action::Uncheck, Some(rest(2).ok_or_else(usage)?), None),
        "fill" => act(
            Action::Fill,
            Some(word(2)?.to_string()),
            Some(rest(3).ok_or_else(usage)?),
        ),
        "select" => act(
            Action::Select,
            Some(word(2)?.to_string()),
            Some(rest(3).ok_or_else(usage)?),
        ),
        "type" => match words.len() {
            0..=2 => Err(usage()),
            3 => act(Action::Type, None, Some(words[2].to_string())),
            _ => act(Action::Type, Some(words[2].to_string()), rest(3)),
        },
        "press" => act(Action::Press, None, Some(rest(2).ok_or_else(usage)?)),
        "scroll" => act(Action::Scroll, rest(2), None),
        _ => Err(usage()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_string).collect()
    }

    /// A parked page is only ended between operations: the slowest answer
    /// an agent can wait for (a `pick`, the longest `wait`) still finds it.
    #[test]
    fn a_parked_page_outlives_every_operation() {
        for op in [
            json!({"op": "pick", "tab": "1"}),
            json!({"op": "wait", "tab": "1", "target": "#x", "timeout": 1e9}),
            json!({"op": "open", "url": "http://localhost:3000/"}),
            json!({"op": "goto", "tab": "1", "url": "http://localhost:3000/"}),
            json!({"op": "snapshot", "tab": "1"}),
        ] {
            assert!(serde_json::from_value::<Op>(op.clone()).is_ok(), "{op}");
            assert!(answer_within(&op) < PARKED_PAGE_IDLE, "{op}");
        }
    }

    #[test]
    fn card_layout_round_trips_and_repairs_what_it_cannot_use() {
        let layout = CardLayout {
            docked: true,
            dock_width: 620.,
            width: 900.,
            height: 500.,
        };
        assert_eq!(CardLayout::from_json(&layout.to_json()), layout);
        assert_eq!(
            layout.to_json(),
            json!({"docked": true, "dockWidth": 620.0, "width": 900.0, "height": 500.0})
        );
        // Missing keys and broken sizes take the defaults; the rest stays.
        let partial = CardLayout::from_json(&json!({"docked": true, "width": -4, "height": 0}));
        assert!(partial.docked);
        assert_eq!(
            (partial.dock_width, partial.width, partial.height),
            (480., 560., 380.)
        );
        assert_eq!(
            CardLayout::from_json(&json!("nonsense")),
            CardLayout::default()
        );
        assert!(!CardLayout::default().docked);
    }

    #[test]
    fn targets_read_like_puppeteer_selectors() {
        assert_eq!(Target::parse("@e12"), Target::Ref("e12".into()));
        assert_eq!(Target::parse("e7"), Target::Ref("e7".into()));
        assert_eq!(
            Target::parse("text/1 reply"),
            Target::Text("1 reply".into())
        );
        assert_eq!(
            Target::parse("aria/button/Send"),
            Target::Aria {
                role: Some("button".into()),
                name: "Send".into()
            }
        );
        // A slash in a plain accessible name isn't a role.
        assert_eq!(
            Target::parse("aria/Search docs/help"),
            Target::Aria {
                role: None,
                name: "Search docs/help".into()
            }
        );
        assert_eq!(
            Target::parse("xpath///button"),
            Target::XPath("//button".into())
        );
        // Words starting with e aren't refs; CSS stays CSS.
        assert_eq!(Target::parse("em"), Target::Css("em".into()));
        assert_eq!(
            Target::parse("#login .submit"),
            Target::Css("#login .submit".into())
        );
    }

    #[test]
    fn the_command_line_reads_each_op() {
        assert_eq!(
            parse_args(&args(
                "open https://x.dev --name slack-app --profile shared --hidden"
            )),
            Ok(Op::Open {
                name: Some("slack-app".into()),
                url: Some("https://x.dev".into()),
                profile: Some("shared".into()),
                show: false
            })
        );
        assert_eq!(
            parse_args(&args("click slack-app text/1 reply")),
            Ok(Op::Act {
                tab: "slack-app".into(),
                action: Action::Click,
                target: Some("text/1 reply".into()),
                text: None,
                dy: None
            })
        );
        assert_eq!(
            parse_args(&args("fill t #email me@x.dev")),
            Ok(Op::Act {
                tab: "t".into(),
                action: Action::Fill,
                target: Some("#email".into()),
                text: Some("me@x.dev".into()),
                dy: None
            })
        );
        // `type` with one word types it where the focus is.
        assert_eq!(
            parse_args(&args("type t hello")),
            Ok(Op::Act {
                tab: "t".into(),
                action: Action::Type,
                target: None,
                text: Some("hello".into()),
                dy: None
            })
        );
        assert_eq!(
            parse_args(&args("wait t text/Done --gone --timeout 5")),
            Ok(Op::Wait {
                tab: "t".into(),
                target: "text/Done".into(),
                gone: true,
                timeout: Some(5.)
            })
        );
        assert_eq!(
            parse_args(&args("eval t document.title")),
            Ok(Op::Eval {
                tab: "t".into(),
                js: "document.title".into()
            })
        );
        assert!(parse_args(&args("click t")).is_err());
        assert!(parse_args(&args("scroll t --dy lots")).is_err());
        assert!(parse_args(&[]).is_err());
    }

    #[test]
    fn json_ops_round_trip_and_default_to_shown() {
        let op: Op = serde_json::from_str(r#"{"op":"open","url":"https://x.dev"}"#).unwrap();
        assert_eq!(
            op,
            Op::Open {
                name: None,
                url: Some("https://x.dev".into()),
                profile: None,
                show: true
            }
        );
        let json = r#"{"op":"act","tab":"t","action":"press","text":"Meta+a"}"#;
        let via_flag = parse_args(&["--json".to_string(), json.to_string()]).unwrap();
        assert_eq!(via_flag, serde_json::from_str::<Op>(json).unwrap());
    }

    #[test]
    fn only_outlook_com_sees_safari_on_a_mac() {
        let own = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/60.5 Safari/605.1.15";
        let mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/60.5 Safari/605.1.15";
        assert_eq!(
            safari_user_agent("https://outlook.live.com/mail/0/", own).as_deref(),
            Some(mac)
        );
        for url in [
            "https://login.live.com/",
            "https://outlook.live.com.example.com/",
            "https://example.com/?to=outlook.live.com",
            "about:blank",
            "",
        ] {
            assert_eq!(safari_user_agent(url, own), None, "{url}");
        }
    }

    #[test]
    fn profiles_parse_and_name_their_store() {
        assert_eq!(Profile::parse(""), Profile::Shared);
        assert_eq!(Profile::parse("Script"), Profile::Agent);
        assert_eq!(
            Profile::parse("repo:/Users/me/code/app"),
            Profile::Repository("/Users/me/code/app".into())
        );
        for profile in [
            Profile::Agent,
            Profile::Private,
            Profile::Session("01a1".into()),
            Profile::Named("Work".into()),
        ] {
            assert_eq!(Profile::parse(&profile.key()), profile);
        }
        let repository = Profile::Repository("/Users/me/code/app".into());
        assert_eq!(repository.name_part().as_deref(), Some("app"));
        assert_eq!(repository.label_key(), "browser.profile.repository");
        let folder = Profile::Repository("/Users/Me/code/app".into()).folder();
        assert!(folder.starts_with("repo_users_me_code_app-"), "{folder}");
        // Names that read the same still get stores of their own.
        assert_ne!(
            Profile::Named("a b".into()).folder(),
            Profile::Named("a_b".into()).folder()
        );
        assert!(!Profile::Named("../..".into()).folder().contains('.'));
        assert_ne!(Profile::Agent.store_id(), Profile::Shared.store_id());
    }

    #[test]
    fn reads_do_not_drive_and_waits_get_their_time() {
        assert!(
            !Op::Snapshot {
                tab: "t".into(),
                root: None,
                text: false,
                nodes: None
            }
            .drives()
        );
        assert!(
            Op::Goto {
                tab: "t".into(),
                url: "u".into()
            }
            .drives()
        );
        assert_eq!(
            Op::Wait {
                tab: "t".into(),
                target: "x".into(),
                gone: false,
                timeout: Some(500.)
            }
            .timeout(),
            125.
        );
    }

    #[test]
    fn agent_javascript_is_an_expression_unless_it_returns() {
        let expression = eval_script("g1", "document.title;");
        assert!(expression.contains("return (document.title\n);"));
        let statements = eval_script("g1", "const a = 1; return a + 1");
        assert!(statements.contains("{\nconst a = 1; return a + 1\n}"));
        // `returnValue` is not `return`.
        let property = eval_script("g1", "event.returnValue");
        assert!(property.contains("return (event.returnValue\n);"));
    }

    #[test]
    fn toast_holes_scale_outwards_and_clamp_to_the_view() {
        let view = [700, 100, 300, 200];
        // Logical (590.4, 40, 900, 100) at 7/6: x 688.8..1050, y 46.6..116.6.
        assert_eq!(
            toast_holes(view, &[[590.4, 40., 900., 100.]], 7. / 6.),
            vec![[0, 0, 300, 17]]
        );
        // Inside the view: left and top round down, right and bottom up.
        assert_eq!(
            toast_holes(view, &[[610.5, 100.5, 620.5, 110.5]], 7. / 6.),
            vec![[12, 17, 12, 12]]
        );
        // Beside it, or only sharing an edge: no hole.
        assert!(toast_holes(view, &[[0., 0., 600., 600.]], 7. / 6.).is_empty());
    }

    #[test]
    fn upload_reads_from_the_command_line_and_as_json() {
        let op = parse_args(&args("upload t #file a.txt /tmp/b.csv")).unwrap();
        assert_eq!(
            op,
            Op::Upload {
                tab: "t".into(),
                target: "#file".into(),
                files: vec![
                    UploadFile::Path("a.txt".into()),
                    UploadFile::Path("/tmp/b.csv".into())
                ],
            }
        );
        assert_eq!(op.drives(), cfg!(target_os = "linux"));
        assert_eq!(op.tab(), Some("t"));
        assert!(parse_args(&args("upload t #file")).is_err());
        // A name that looks like an option is a file too, never left out.
        assert_eq!(
            parse_args(&args("upload t #file a.txt --notes.txt --name")).unwrap(),
            Op::Upload {
                tab: "t".into(),
                target: "#file".into(),
                files: ["a.txt", "--notes.txt", "--name"]
                    .map(|file| UploadFile::Path(file.into()))
                    .into(),
            }
        );
        let mut op: Op = serde_json::from_str(
            r#"{"op":"upload","tab":"t","target":"e3","files":["a.txt",{"name":"b.bin","base64":"aGk="}]}"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let odd = std::ffi::OsStr::from_bytes(b"/caf\xe9");
            assert!(op.clone().resolve_paths(odd.as_ref()).is_err());
        }
        op.resolve_paths(std::path::Path::new("/work")).unwrap();
        let Op::Upload { files, .. } = op else {
            panic!("not an upload")
        };
        // Joined with the system's own separator.
        let joined = std::path::Path::new("/work").join("a.txt");
        assert_eq!(
            files,
            [
                UploadFile::Path(joined.to_str().unwrap().into()),
                UploadFile::Content {
                    name: "b.bin".into(),
                    base64: "aGk=".into()
                },
            ]
        );
    }

    #[test]
    fn existing_ops_still_parse() {
        for op in [
            json!({"op": "tabs"}),
            json!({"op": "open", "url": "http://x.dev"}),
            json!({"op": "act", "tab": "t", "action": "click", "target": "#a"}),
            json!({"op": "release", "tab": "t"}),
        ] {
            assert!(serde_json::from_value::<Op>(op.clone()).is_ok(), "{op}");
        }
    }

    #[test]
    fn accept_reads_extensions_and_mime_types() {
        let csv = Some("text/csv");
        assert!(accepts("", "a.exe", None));
        assert!(accepts("*/*", "a.exe", None));
        assert!(accepts(".csv, .XLSX", "Report.xlsx", None));
        assert!(!accepts(".csv,.xlsx", "a.txt", Some("text/plain")));
        assert!(!accepts(".csv", "csv", None));
        assert!(accepts("image/*,.pdf", "p.PNG", Some("image/png")));
        assert!(accepts("image/*,.pdf", "d.pdf", None));
        assert!(accepts("Text/CSV", "a.csv", csv));
        assert!(!accepts("image/*", "a.csv", csv));
        assert!(!accepts("image/*", "a", None));
        // What isn't a type or an extension restricts nothing.
        for accept in [
            "/",
            "image/",
            "/*",
            "/png",
            "*/png",
            "image/p*",
            "image/png;q=1",
            "a b/c",
            ".",
        ] {
            assert!(accepts(accept, "a.csv", csv), "{accept:?}");
            let with_png = format!("image/png, {accept}");
            assert!(!accepts(&with_png, "a.csv", csv), "{with_png:?}");
            assert!(accepts(&with_png, "p.png", Some("image/png")));
        }
        assert!(accepts("image/svg+xml", "a.svg", Some("image/svg+xml")));
    }

    #[test]
    fn a_chooser_takes_only_files_it_allows() {
        let files = [
            ("a.csv".to_string(), Some("text/csv".to_string())),
            ("b.txt".to_string(), Some("text/plain".to_string())),
        ];
        assert_eq!(check_chooser(&files, true, ".csv,.txt"), Ok(()));
        assert_eq!(check_chooser(&files[..1], false, ".csv"), Ok(()));
        assert_eq!(
            check_chooser(&files, false, "").unwrap_err().0,
            "not_multiple"
        );
        assert_eq!(
            check_chooser(&files, true, ".csv").unwrap_err().0,
            "not_accepted"
        );
    }

    #[test]
    fn uploaded_names_and_content_are_bounded() {
        for name in ["", ".", "..", "a/b", "..\\x", "a..b", "a\0"] {
            assert!(!valid_file_name(name), "{name:?}");
        }
        assert!(valid_file_name("Q3 report (final).xlsx"));
        let content = |name: &str, base64: String| UploadFile::Content {
            name: name.into(),
            base64,
        };
        let limit = UPLOAD_LIMIT / 3 * 4;
        assert_eq!(check_upload(&[content("a", "a".repeat(limit))]), Ok(()));
        // Line breaks, as `base64` writes them, don't count.
        let wrapped = format!("{}\n", "a".repeat(limit));
        assert_eq!(check_upload(&[content("a", wrapped)]), Ok(()));
        let kind = |files: &[UploadFile]| check_upload(files).unwrap_err().0;
        assert_eq!(kind(&[]), "bad_op");
        assert_eq!(kind(&[content("../a", "aGk=".into())]), "bad_name");
        assert_eq!(kind(&[content("a", "a".repeat(limit + 8))]), "too_large");
        // The limit is for the whole upload.
        let half = content("a", "a".repeat(limit / 2 + 4));
        assert_eq!(kind(&[half.clone(), half]), "too_large");
    }

    #[test]
    fn only_the_whole_command_reads_stdin() {
        assert!(reads_stdin(&args("--json -")));
        for line in [
            "click t Report --json -",
            "upload t #f --json -",
            "--json {}",
            "-",
        ] {
            assert!(!reads_stdin(&args(line)), "{line}");
        }
    }

    #[test]
    fn file_content_is_only_in_the_branch_for_its_site() {
        let script = site_script("https://a.example", "g1", "uploadPart", &json!(["secret"]));
        let (site, other) = script.rsplit_once(" : ").unwrap();
        assert!(site.contains(r#"=== "https://a.example" ? "#));
        assert!(site.ends_with(r#"run("g1", "uploadPart", ["secret"])"#));
        assert_eq!(
            other,
            r#"window.__gentleBrowser.run("g1", "uploadPart", [])"#
        );
    }

    #[test]
    fn choosers_are_cancelled_only_while_an_agent_drives() {
        let mut gate = ChooserGate::default();
        assert!(!gate.cancels(), "the user's page keeps its own window");
        assert_eq!(gate.blocked(), 0);
        gate.driven = true;
        assert!(gate.cancels());
        assert_eq!(gate.blocked(), 1);
        gate.driven = false;
        assert!(!gate.cancels(), "handed back");
        assert_eq!(gate.blocked(), 1);
    }
}
