//! Reading a hosted plugin's parameters for a list of its knobs (PLG-080): their shape, their
//! values now and the plugin's text for them. The questions go to the instance that plays,
//! and the host answers on the plugin's own thread; nothing here waits for the answer.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;

use super::{PluginLink, PluginServer};
use crate::wire::{MAX_ASKS, ParamAnswer, ParamAsk, ToHost};

/// The most reads one plugin keeps; an older one not taken by then is forgotten.
const MAX_READS: usize = 8;

pub type ReadResult = Result<Vec<ParamAnswer>, String>;

/// The reads of one plugin, waiting or answered and not yet taken.
#[derive(Default)]
pub(super) struct Reads {
    next: u64,
    waiting: VecDeque<(u64, Option<ReadResult>)>,
}

impl Reads {
    /// Fails what is still waiting: the host that was to answer is gone.
    pub(super) fn host_gone(&mut self) {
        for (_, reply) in &mut self.waiting {
            if reply.is_none() {
                *reply = Some(Err("プラグインのプロセスが終了しました".into()));
            }
        }
    }
}

impl PluginLink {
    fn begin_read(&self) -> u64 {
        let mut inner = self.lock();
        let reads = &mut inner.reads;
        reads.next += 1;
        let request = reads.next;
        if reads.waiting.len() == MAX_READS {
            reads.waiting.pop_front();
        }
        reads.waiting.push_back((request, None));
        request
    }

    pub(super) fn finish_read(&self, request: u64, result: ReadResult) {
        let mut inner = self.lock();
        if let Some((_, reply)) = inner
            .reads
            .waiting
            .iter_mut()
            .find(|(r, reply)| *r == request && reply.is_none())
        {
            *reply = Some(result);
        }
    }

    /// The answer to [`PluginServer::read_params`]'s `request`, once it came (then it is
    /// forgotten). `None` while it is on its way; an error when it was forgotten.
    pub fn take_read(&self, request: u64) -> Option<ReadResult> {
        let mut inner = self.lock();
        let waiting = &mut inner.reads.waiting;
        let Some(at) = waiting.iter().position(|(r, _)| *r == request) else {
            return Some(Err("パラメーターの問い合わせが取り消されました".into()));
        };
        waiting[at].1.as_ref()?;
        waiting.remove(at).and_then(|(_, reply)| reply)
    }

    /// Lets go of a read that is no longer wanted.
    pub fn forget_read(&self, request: u64) {
        self.lock().reads.waiting.retain(|(r, _)| *r != request);
    }
}

impl PluginServer {
    /// Asks the instance that plays about its parameters. Returns at once: the answer is
    /// taken with [`PluginLink::take_read`].
    pub fn read_params(&self, link: &PluginLink, asks: Vec<ParamAsk>) -> u64 {
        let request = link.begin_read();
        if asks.len() > MAX_ASKS {
            link.finish_read(request, Err(format!("{} questions at once", asks.len())));
            return request;
        }
        let mut st = self.inner.lock();
        let slot = link.slot.load(Ordering::Acquire);
        if st.slots.contains_key(&slot) {
            if !st.send(&ToHost::ReadParams {
                slot,
                request,
                asks,
            }) {
                link.finish_read(request, Err("プラグインへの送信ができません".into()));
            }
        } else {
            link.finish_read(request, Err("プラグインが開かれていません".into()));
        }
        request
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_answered_once_and_bounded() {
        let link = PluginLink::default();
        let a = link.begin_read();
        assert_eq!(link.take_read(a), None, "still on its way");
        link.finish_read(a, Ok(Vec::new()));
        // A second answer to the same request is ignored.
        link.finish_read(a, Err("late".into()));
        assert_eq!(link.take_read(a), Some(Ok(Vec::new())));
        assert!(link.take_read(a).unwrap().is_err(), "taken once");
        let first = link.begin_read();
        for _ in 0..MAX_READS {
            link.begin_read();
        }
        assert_eq!(link.lock().reads.waiting.len(), MAX_READS);
        assert!(
            link.take_read(first).unwrap().is_err(),
            "the oldest was let go"
        );
        let b = link.begin_read();
        link.lock().reads.host_gone();
        assert!(link.take_read(b).unwrap().is_err());
        let c = link.begin_read();
        link.forget_read(c);
        link.finish_read(c, Ok(Vec::new()));
        assert!(link.take_read(c).unwrap().is_err());
    }
}
