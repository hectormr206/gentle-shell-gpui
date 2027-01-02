//! Only automatic inventories have these budgets. Explicit reads and actions
//! use the ordinary Git runners, whose budget is generous ([`super::git`]).

use std::time::Duration;

use super::Folder;
use super::bounded::capture;

/// A complete result, including Git's exit code. No result on a launch,
/// transport or budget failure: callers must not try another diff then.
pub(super) fn passive_git(cwd: &Folder, args: &[&str]) -> Option<(i32, String)> {
    if cwd.is_remote() {
        let out = super::on_machine(cwd, &[], args, None).ok()?;
        return (!out.truncated).then_some((out.code?, out.stdout));
    }
    // In the full suite on a busy Windows machine one Git run has taken more
    // than 5 s: the tests wait for its answer, not for its speed.
    const DEADLINE: Duration = Duration::from_secs(if cfg!(test) { 20 } else { 5 });
    let mut command = crate::features::backend::git_within(cwd, &[], DEADLINE);
    let (code, bytes) = capture(command.args(args), DEADLINE, 16 * 1024 * 1024).ok()?;
    Some((code, String::from_utf8_lossy(&bytes).into_owned()))
}
