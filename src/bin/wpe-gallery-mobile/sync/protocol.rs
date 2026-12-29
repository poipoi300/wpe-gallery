//! The helper owns Steam launch, pairing, transfer and persistence. The UI
//! never reads Steam account data or makes network connections.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[default]
    Steam,
    Pc,
}

#[derive(Default, Deserialize)]
pub struct Status {
    pub ok: bool,
    pub message: String,
    pub source: Source,
    pub persistent: bool,
    pub free: u64,
    pub limit_mib: u32,
    pub resources_bytes: u64,
    pub wifi_only: bool,
    pub automatic: bool,
    pub paused: bool,
    pub busy: bool,
    pub paired: bool,
    pub all: bool,
    pub code: String,
    pub items: Vec<Item>,
}

#[derive(Default, Deserialize)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub bytes: u64,
    pub selected: bool,
    pub available: bool,
    pub needs_resources: bool,
    pub installed: bool,
    pub update: bool,
    pub variant: String,
}

impl Status {
    pub fn counts(&self) -> (usize, u64) {
        let (mut count, mut bytes, mut resources) = (0, 0_u64, false);
        for item in self
            .items
            .iter()
            .filter(|item| item.available && item.selected)
        {
            count += 1;
            bytes = bytes.saturating_add(item.bytes);
            resources |= item.needs_resources;
        }
        if resources {
            bytes = bytes.saturating_add(self.resources_bytes);
        }
        (count, bytes)
    }

    pub fn toggle(&self, id: &str) -> Request {
        let ids = self
            .items
            .iter()
            .filter(|item| item.available && item.selected != (item.id == id))
            .map(|item| item.id.clone())
            .collect();
        Request::Select(ids)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Status,
    Source(Source),
    Limit(u32),
    Wifi(bool),
    Auto(bool),
    OpenSteam,
    Pair(String),
    Trust,
    Forget,
    Refresh,
    All,
    Select(Vec<String>),
    Sync,
    Pause,
    Resume,
    Remove(String),
}

impl Request {
    fn wire(self) -> (&'static str, Value) {
        match self {
            Self::Status => ("status", json!({})),
            Self::Source(value) => ("configure", json!({"source":value})),
            Self::Limit(value) => ("configure", json!({"limit_mib":value})),
            Self::Wifi(value) => ("configure", json!({"wifi_only":value})),
            Self::Auto(value) => ("configure", json!({"automatic":value})),
            Self::OpenSteam => ("open-steam", json!({})),
            Self::Pair(host) => ("pair", json!({"host":host})),
            Self::Trust => ("trust", json!({})),
            Self::Forget => ("forget", json!({})),
            Self::Refresh => ("refresh", json!({})),
            Self::All => ("select", json!({"all":true})),
            Self::Select(ids) => ("select", json!({"all":false, "ids":ids})),
            Self::Sync => ("sync", json!({})),
            Self::Pause => ("pause", json!({})),
            Self::Resume => ("resume", json!({})),
            Self::Remove(id) => ("remove", json!({"id":id})),
        }
    }

    pub fn run(self) -> Result<Status> {
        const MAX_RESPONSE: u64 = 16 * 1024 * 1024;
        let (verb, body) = self.wire();
        let input = serde_json::to_vec(&body)?;
        ensure!(input.len() <= 1024 * 1024, "Selection too large.");
        let mut child = Command::new("nx-wall-sync")
            .arg(verb)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut bytes = Vec::new();
        let response = (|| {
            child.stdin.take().expect("piped stdin").write_all(&input)?;
            child
                .stdout
                .take()
                .expect("piped stdout")
                .take(MAX_RESPONSE + 1)
                .read_to_end(&mut bytes)
        })();
        if response.is_err() || bytes.len() as u64 > MAX_RESPONSE {
            let _ = child.kill();
        }
        let exit = child.wait()?;
        response?;
        ensure!(bytes.len() as u64 <= MAX_RESPONSE, "Catalog too large.");
        // The helper supplies actionable status for both success and failure.
        let mut status: Status = serde_json::from_slice(&bytes)?;
        status.ok &= exit.success();
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_resources_are_budgeted_once_and_unavailable_rows_are_excluded() {
        let mut state = Status {
            resources_bytes: 4800,
            items: (0..4)
                .map(|n| Item {
                    id: format!("{n}"),
                    bytes: 120,
                    available: n != 3,
                    needs_resources: n != 0,
                    selected: true,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        assert_eq!(state.counts(), (3, 5160));
        assert_eq!(
            state.toggle("1"),
            Request::Select(vec!["0".into(), "2".into()])
        );
        state.items[1].selected = false;
        state.items[2].selected = false;
        assert_eq!(state.counts(), (1, 120));
    }

    #[test]
    fn selection_is_by_opaque_id_and_turns_off_all_for_individual_edits() {
        let items = ["third", "first", "other"]
            .into_iter()
            .map(|s| Item {
                id: s.into(),
                bytes: 42,
                selected: true,
                available: true,
                ..Default::default()
            })
            .collect();
        let state = Status {
            all: true,
            items,
            ..Default::default()
        };
        assert_eq!(state.counts(), (3, 126));
        assert_eq!(
            state.toggle("first").wire(),
            ("select", json!({"all":false,"ids":["third","other"]}))
        );
        assert_eq!(Request::All.wire(), ("select", json!({"all":true})));
        assert_eq!(
            Request::Select(Vec::new()).wire(),
            ("select", json!({"all":false,"ids":[]}))
        );
        assert_eq!(
            Request::Source(Source::Pc).wire(),
            ("configure", json!({"source":"pc"}))
        );
        assert_eq!(Request::OpenSteam.wire(), ("open-steam", json!({})));
    }
}
