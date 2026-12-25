// 画面が再生機の中身や、履歴・保存の状態に直に触ると落ちる（owner-reads）。
fn rate(s: &Studio) -> Option<u32> {
    s.transport.host().map(|h| h.rate()) //~ owner-reads
}

fn take(s: &mut Studio) {
    if let Some(host) = s.transport.host_mut() { //~ owner-reads
        host.record_stop();
    }
}

fn history(s: &mut Studio) -> bool {
    let undo = s.song.session().can_undo(); //~ owner-reads
    let saved = !s.song.session().unsaved(); //~ owner-reads
    s.song.session_mut().begin_group(); //~ owner-reads
    s.song.session_mut().end_group(); //~ owner-reads
    undo && saved
}

// 例外の印では外せない（数は design-lint.toml の host_only で固定する）。
fn marked(s: &Studio) -> bool {
    // design-lint: allow(owner-reads) 外したい //~ unknown-rule
    s.transport.host().is_some() //~ owner-reads
}
