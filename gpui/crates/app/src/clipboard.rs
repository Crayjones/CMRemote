//! Session clipboard sharing (SessionClipboard.cpp): one host clipboard endpoint
//! shared by every RDP/VNC session, each session's sharing permission and focus, and
//! the stamps that keep a late transfer from landing after the route moved on.
//!
//! [`Clipboards`] is the endpoint plus every session's `SessionClipboard`. Its
//! operations return what Qt emits as signals ([`Action`]); the caller sends them to
//! the sessions. The host clipboard is reached through [`Host`], so the parity driver
//! can use a private one and never touch the user's clipboard.

use cmremote_remote_protocols::clipboard::{units, MAX_TEXT_UNITS};
use cmremote_remote_protocols::{ClipboardControl, ClipboardStamp};
use std::collections::BTreeMap;

/// The host clipboard (ClipboardEndpoint's readText/writeText).
pub trait Host {
    fn read(&mut self) -> Option<String>;
    fn write(&mut self, text: &str);
}

/// SessionClipboard's signals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// `configure`: the worker's ClipboardControl.
    Configure(u64, ClipboardControl),
    /// `localText`: the host clipboard's text for the server.
    LocalText(u64, String, ClipboardStamp),
}

#[derive(Default)]
struct Member {
    permission: u64,
    enabled: bool,
    focused: bool,
}

/// ClipboardEndpoint and the sessions' SessionClipboards, by session id.
#[derive(Default)]
pub struct Clipboards {
    owner: Option<u64>,
    remote_source: Option<u64>,
    route: u64,
    revision: u64,
    observed: bool,
    last: Option<String>,
    remote_text: Option<String>,
    members: BTreeMap<u64, Member>,
    actions: Vec<Action>,
}

/// SystemClipboard::readText's limit: longer text is not shared.
pub fn readable(text: Option<String>) -> Option<String> {
    text.filter(|text| units(text) <= MAX_TEXT_UNITS)
}

impl Clipboards {
    pub fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.actions)
    }

    /// The session that owns the host clipboard's route, if it shares and is focused.
    pub fn owner(&self) -> Option<u64> {
        self.owner
    }

    pub fn enabled(&self, id: u64) -> bool {
        self.members.get(&id).is_some_and(|m| m.enabled)
    }

    /// Whether `text` differs from what the endpoint last observed (QClipboard::dataChanged).
    pub fn stale(&self, text: &Option<String>) -> bool {
        !self.observed || *text != self.last
    }

    fn owns(&self, id: u64) -> bool {
        self.owner == Some(id)
    }

    fn stamp(&self, id: u64) -> ClipboardStamp {
        let permission = self.members.get(&id).map_or(0, |m| m.permission);
        ClipboardStamp { permission, route: self.route, host: self.revision }
    }

    fn configure(&mut self, id: u64, enabled: bool, focused: bool) {
        let stamp = self.stamp(id);
        self.actions.push(Action::Configure(id, ClipboardControl { enabled, focused, stamp }));
    }

    /// ClipboardEndpoint::observe.
    fn observe(&mut self, host: &mut dyn Host) -> Option<String> {
        let text = host.read();
        if !self.observed || text != self.last {
            self.observed = true;
            self.last = text.clone();
            self.revision += 1;
            if text != self.remote_text {
                self.remote_source = None;
                self.remote_text = None;
            }
        }
        text
    }

    /// ClipboardEndpoint::claim, with every sharing session's routeChanged handler.
    fn claim(&mut self, owner: Option<u64>) {
        if self.owner == owner {
            return;
        }
        self.owner = owner;
        self.route += 1;
        let ids: Vec<(u64, bool)> = self.members.iter().filter(|(_, m)| m.enabled).map(|(id, m)| (*id, m.focused)).collect();
        for (id, focused) in ids {
            let owns = self.owns(id);
            self.configure(id, true, focused && owns);
        }
    }

    /// ClipboardEndpoint::release.
    fn release(&mut self, id: u64) {
        if self.owns(id) {
            self.last = None;
            self.remote_text = None;
            self.remote_source = None;
            self.observed = false;
            self.revision += 1;
            self.claim(None);
        } else if self.remote_source == Some(id) {
            self.remote_text = None;
            self.remote_source = None;
        }
    }

    fn echo(&self, id: u64, text: &str) -> bool {
        self.remote_source == Some(id) && self.remote_text.as_deref() == Some(text)
    }

    /// ClipboardEndpoint::writeRemote.
    fn write_remote(&mut self, host: &mut dyn Host, id: u64, text: &str) {
        self.remote_source = Some(id);
        self.remote_text = Some(text.to_string());
        self.last = Some(text.to_string());
        self.observed = true;
        self.revision += 1;
        host.write(text);
    }

    /// SessionClipboard::setEnabled.
    pub fn set_enabled(&mut self, host: &mut dyn Host, id: u64, enabled: bool) {
        let member = self.members.entry(id).or_default();
        if member.enabled == enabled {
            return;
        }
        member.enabled = enabled;
        member.permission += 1;
        let focused = member.focused;
        if enabled {
            if focused {
                self.claim(Some(id));
                self.synchronize(host, id);
            } else {
                self.configure(id, true, false);
            }
        } else {
            self.release(id);
            self.configure(id, false, false);
        }
    }

    /// SessionClipboard::setFocused.
    pub fn set_focused(&mut self, host: &mut dyn Host, id: u64, focused: bool) {
        let member = self.members.entry(id).or_default();
        if member.focused == focused {
            return;
        }
        member.focused = focused;
        if !member.enabled {
            return;
        }
        if focused {
            self.claim(Some(id));
            self.synchronize(host, id);
        } else {
            self.configure(id, true, false);
        }
    }

    /// SessionClipboard::synchronize.
    fn synchronize(&mut self, host: &mut dyn Host, id: u64) {
        let Some(member) = self.members.get(&id) else { return };
        if !member.enabled || !member.focused || !self.owns(id) {
            return;
        }
        let text = self.observe(host);
        self.configure(id, true, true);
        if let Some(text) = text {
            if !self.echo(id, &text) {
                let stamp = self.stamp(id);
                self.actions.push(Action::LocalText(id, text, stamp));
            }
        }
    }

    /// The endpoint's `changed` signal: the sharing, focused owner synchronizes.
    pub fn changed(&mut self, host: &mut dyn Host) {
        if let Some(id) = self.owner {
            self.synchronize(host, id);
        }
    }

    /// SessionClipboard::receive: remote text, written to the host clipboard only for
    /// the current permission, route and host revision.
    pub fn receive(&mut self, host: &mut dyn Host, id: u64, text: &str, stamp: ClipboardStamp) {
        let Some(member) = self.members.get(&id) else { return };
        let (enabled, focused, permission) = (member.enabled, member.focused, member.permission);
        if !enabled || !self.owns(id) || stamp.permission != permission || stamp.route != self.route {
            return;
        }
        self.observe(host);
        if stamp.host != self.revision || cmremote_remote_protocols::clipboard::encode_text(text).is_none() {
            return;
        }
        self.write_remote(host, id, text);
        self.configure(id, true, focused);
    }

    /// SessionClipboard::reset.
    pub fn reset(&mut self, host: &mut dyn Host, id: u64) {
        self.set_enabled(host, id, false);
        if let Some(member) = self.members.get_mut(&id) {
            member.focused = false;
        }
    }

    /// The session closed (~SessionClipboard).
    pub fn remove(&mut self, host: &mut dyn Host, id: u64) {
        self.reset(host, id);
        self.members.remove(&id);
        self.actions.retain(|action| match action {
            Action::Configure(member, _) | Action::LocalText(member, ..) => *member != id,
        });
    }
}

/// A private clipboard (the parity driver's, like Qt's test endpoints).
#[derive(Default)]
pub struct Memory(pub Option<String>);

impl Host for Memory {
    fn read(&mut self) -> Option<String> {
        readable(self.0.clone())
    }
    fn write(&mut self, text: &str) {
        self.0 = Some(text.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configure(actions: &[Action]) -> Vec<(u64, bool, bool)> {
        actions.iter().filter_map(|a| match a {
            Action::Configure(id, c) => Some((*id, c.enabled, c.focused)),
            _ => None,
        }).collect()
    }

    fn local(actions: &[Action]) -> Vec<(u64, String, ClipboardStamp)> {
        actions.iter().filter_map(|a| match a {
            Action::LocalText(id, text, stamp) => Some((*id, text.clone(), *stamp)),
            _ => None,
        }).collect()
    }

    #[test]
    fn focus_shares_the_host_text_and_remote_text_comes_back_once() {
        let mut host = Memory(Some("host".into()));
        let mut c = Clipboards::default();
        c.set_enabled(&mut host, 1, true);
        assert_eq!(configure(&c.take_actions()), vec![(1, true, false)]);
        c.set_focused(&mut host, 1, true);
        let actions = c.take_actions();
        assert_eq!(configure(&actions), vec![(1, true, true), (1, true, true)]);
        let sent = local(&actions);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "host");
        // The server answers with its text under the same stamp: written to the host.
        c.receive(&mut host, 1, "remote", sent[0].2);
        assert_eq!(host.0.as_deref(), Some("remote"));
        // Refocusing does not echo the remote text back.
        c.set_focused(&mut host, 1, false);
        c.set_focused(&mut host, 1, true);
        assert!(local(&c.take_actions()).is_empty());
    }

    #[test]
    fn stale_stamps_are_rejected() {
        let mut host = Memory(Some("host".into()));
        let mut c = Clipboards::default();
        c.set_enabled(&mut host, 1, true);
        c.set_focused(&mut host, 1, true);
        let stamp = local(&c.take_actions())[0].2;
        // The user copies something else: the revision moves on.
        host.0 = Some("newer".into());
        c.changed(&mut host);
        c.receive(&mut host, 1, "remote", stamp);
        assert_eq!(host.0.as_deref(), Some("newer"));
        // Another session takes the route.
        c.set_enabled(&mut host, 2, true);
        c.set_focused(&mut host, 2, true);
        let current = local(&c.take_actions()).last().unwrap().2;
        c.receive(&mut host, 1, "remote", current);
        assert_eq!(host.0.as_deref(), Some("newer"));
    }

    #[test]
    fn disabling_releases_the_route() {
        let mut host = Memory(None);
        let mut c = Clipboards::default();
        c.set_enabled(&mut host, 1, true);
        c.set_focused(&mut host, 1, true);
        assert_eq!(c.owner(), Some(1));
        c.take_actions();
        c.set_enabled(&mut host, 1, false);
        assert_eq!(c.owner(), None);
        assert_eq!(configure(&c.take_actions()), vec![(1, false, false)]);
    }
}
