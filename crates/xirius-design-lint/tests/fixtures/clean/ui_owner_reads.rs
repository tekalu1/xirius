// 口を通して読む・口そのもの・選択と表示の状態・試験のコード。何も出ない。
fn rate(s: &Studio) -> Option<u32> {
    s.transport.readings().rate
}

fn history(s: &mut Studio) -> bool {
    s.song.begin_group();
    s.song.end_group();
    let picked = s.song.session().state.selection.is_empty();
    s.song.can_undo() && !s.song.unsaved() && picked
}

impl Transport {
    pub fn host(&self) -> Option<&SessionHost> {
        self.player.as_ref().map(|pl| &pl.host)
    }

    fn tone_playing(&mut self) -> bool {
        self.host_mut().is_some_and(|h| h.tone_left() > 0)
    }
}

#[cfg(test)]
mod tests {
    fn checks(s: &Studio) {
        assert!(s.transport.host().is_some());
        assert!(s.song.session().can_undo());
    }
}
