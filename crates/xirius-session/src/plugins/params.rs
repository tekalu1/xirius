//! Reading a hosted plugin's parameters for a list of its knobs (PLG-080). The question goes
//! to the instance that plays; the answer is taken later, so the caller never waits.

use xirius_core::id::PluginId;
use xirius_engine::server::ReadResult;
use xirius_engine::wire::ParamAsk;

use super::PluginLoader;

impl PluginLoader {
    /// Asks the plugin `id` about its parameters; `None` when it is not running in a host.
    pub fn read_params(&self, id: PluginId, asks: Vec<ParamAsk>) -> Option<u64> {
        let r = self.playing_remote(id)?;
        Some(r.server.read_params(&r.link, asks))
    }

    /// The answer to a [`read_params`](Self::read_params), once it came. An error when the
    /// plugin is no longer in a host.
    pub fn take_read(&self, id: PluginId, request: u64) -> Option<ReadResult> {
        match self.playing_remote(id) {
            Some(r) => r.link.take_read(request),
            None => Some(Err("プラグインが開かれていません".into())),
        }
    }

    /// Lets go of a read that is no longer wanted.
    pub fn forget_read(&self, id: PluginId, request: u64) {
        if let Some(r) = self.playing_remote(id) {
            r.link.forget_read(request);
        }
    }
}
