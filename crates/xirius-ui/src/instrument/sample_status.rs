//! Per-pad feedback for the file command and the audio block that takes its result.
use serde_json::{Map, Value};
use xirius_core::{
    id::PluginId,
    model::{Plugin, Project},
};
use xirius_session::host::{SampleLoad, SampleStatus};

use crate::studio::Studio;

#[derive(Debug)]
pub(crate) struct Intake {
    id: PluginId,
    pads: Vec<Option<usize>>,
    load: SampleLoad,
}

fn pad_for_index(plugin: &Plugin, index: u64) -> Option<usize> {
    let def = plugin.builtin()?;
    (!def.per_pad.is_empty() && index > 0 && index <= plugin.samples.len() as u64)
        .then(|| def.file_pad(&plugin.params, index as usize - 1))
}

fn pad_files(plugin: &Plugin, pad: Option<usize>) -> Vec<String> {
    plugin
        .samples
        .iter()
        .enumerate()
        .filter(|(i, _)| pad_for_index(plugin, *i as u64 + 1) == pad)
        .map(|(_, name)| name.clone())
        .collect()
}

pub(crate) fn label(status: SampleStatus<'_>) -> &'static str {
    match status {
        SampleStatus::Loading => "読み込み中",
        SampleStatus::Failed { .. } => "読み込み失敗",
    }
}

impl Studio {
    pub(crate) fn prune_sample_failures(&mut self, project: &Project) {
        self.instruments.sample_failures.retain(|(id, pad), files| {
            project
                .tracks
                .values()
                .flat_map(|track| &track.inserts)
                .find(|plugin| plugin.id == *id)
                .is_some_and(|plugin| *files == pad_files(plugin, *pad))
        });
    }

    pub(crate) fn begin_sample_intake(&mut self, command: &str, args: &Map<String, Value>) {
        if !xirius_session::sample_files::NAMES.contains(&command) {
            return;
        }
        let Some(id) = args
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| id.parse().ok())
        else {
            return;
        };
        let p = self.project();
        let Some(plugin) = p
            .tracks
            .values()
            .flat_map(|t| &t.inserts)
            .find(|x| x.id == id)
        else {
            return;
        };
        let Some(def) = plugin.builtin() else {
            return;
        };
        let pads = if def.per_pad.is_empty() {
            vec![None]
        } else if let Some(index) = args.get("index").and_then(Value::as_u64) {
            pad_for_index(plugin, index).into_iter().map(Some).collect()
        } else {
            let names: Vec<_> = args
                .get("path")
                .and_then(Value::as_str)
                .into_iter()
                .chain(
                    args.get("paths")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|item| item.get("path").and_then(Value::as_str)),
                )
                .map(str::to_owned)
                .collect();
            let from = args
                .get("pad")
                .and_then(Value::as_str)
                .and_then(xirius_params::pad_of);
            let flag = |key: &str| args.get(key).and_then(Value::as_bool).unwrap_or(false);
            let mut target = plugin.clone();
            if flag("replace") {
                target.samples.clear();
            }
            let estimated = if flag("browse") {
                xirius_core::commands::samples::kit_browse(
                    &xirius_core::commands::samples::used_pads(def, &target),
                    from.unwrap_or(0),
                    &names,
                )
                .1
            } else {
                xirius_session::sample_files::kit_estimate(&target, &names, from, flag("layers"))
            };
            estimated.into_iter().map(Some).collect()
        };
        for &pad in &pads {
            self.instruments.sample_failures.remove(&(id, pad));
        }
        self.instruments.sample_intake = Some(Intake {
            id,
            pads,
            load: SampleLoad::new(id),
        });
    }

    pub(crate) fn finish_sample_intake(&mut self, command: &str, data: &Value) -> bool {
        if !xirius_session::sample_files::NAMES.contains(&command) {
            return false;
        }
        let Some(Intake { id, pads, load }) = self.instruments.sample_intake.take() else {
            return false;
        };
        let mut pads = data
            .get("pads")
            .and_then(Value::as_array)
            .map_or(pads, |pads| {
                pads.iter()
                    .filter_map(|v| v.as_str().and_then(xirius_params::pad_of))
                    .map(Some)
                    .collect()
            });
        let p = self.project();
        if let Some(index) = data.get("index").and_then(Value::as_u64)
            && let Some(plugin) = p
                .tracks
                .values()
                .flat_map(|t| &t.inserts)
                .find(|x| x.id == id)
        {
            pads = vec![pad_for_index(plugin, index)];
        }
        for &pad in &pads {
            self.instruments.sample_failures.remove(&(id, pad));
        }
        if let Some(host) = self.transport.host_mut() {
            host.finish_sample_intake(id, pads, load);
            return false;
        }
        self.transport.sample_start = Some((id, load));
        self.instruments.sample_starting = Some((id, pads));
        true
    }

    pub(crate) fn fail_sample_intake(&mut self, command: &str, error: String) -> bool {
        if !xirius_session::sample_files::NAMES.contains(&command) {
            return false;
        }
        let Some(intake) = self.instruments.sample_intake.take() else {
            return false;
        };
        let p = self.project();
        if let Some(plugin) = p
            .tracks
            .values()
            .flat_map(|t| &t.inserts)
            .find(|x| x.id == intake.id)
        {
            for pad in intake.pads {
                self.instruments
                    .sample_failures
                    .insert((intake.id, pad), pad_files(plugin, pad));
            }
        }
        self.error_on(intake.id, error);
        true
    }

    pub(crate) fn sample_status(
        &self,
        plugin: &Plugin,
        pad: Option<usize>,
    ) -> Option<SampleStatus<'_>> {
        let id = plugin.id;
        let windows = &self.instruments;
        if windows
            .sample_intake
            .as_ref()
            .is_some_and(|intake| intake.id == id && intake.pads.contains(&pad))
            || windows
                .sample_starting
                .as_ref()
                .is_some_and(|(loading, pads)| *loading == id && pads.contains(&pad))
        {
            return Some(SampleStatus::Loading);
        }
        self.transport
            .host()
            .and_then(|host| host.sample_status(id, pad))
            .or_else(|| {
                windows
                    .sample_failures
                    .get(&(id, pad))
                    .filter(|files| **files == pad_files(plugin, pad))
                    .map(|files| SampleStatus::Failed {
                        previous_name: files.first().map(String::as_str),
                    })
            })
    }
}
