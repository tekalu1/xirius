//! Every command of the session's registry says where it runs with the song on another PC
//! (ARC-060): a `Session` command without a mark would be refused, and this names it.

use xirius_core::commands::remote::MARKS;

#[test]
fn every_command_has_a_remote_mark() {
    let r = xirius_session::commands::registry();
    let unmarked: Vec<&str> = r
        .all()
        .iter()
        .filter(|d| d.remote().is_none())
        .map(|d| d.name)
        .collect();
    assert!(
        unmarked.is_empty(),
        "遠隔での扱いの印がありません（xirius-core/src/commands/remote.rs に足す）: {unmarked:?}"
    );
}

#[test]
fn every_mark_names_a_command() {
    let r = xirius_session::commands::registry();
    let stale: Vec<&str> = MARKS
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| r.all().iter().all(|d| d.name != *n))
        .collect();
    assert!(stale.is_empty(), "表に無いコマンドの印: {stale:?}");
}
