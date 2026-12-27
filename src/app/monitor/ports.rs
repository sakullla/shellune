//! Per-session port filters and row positions for the dock and full page.

use super::{NetworkPortEntry, SessionMonitorState, format_socket_endpoint};
use gpui::{Pixels, ScrollStrategy, UniformListScrollHandle};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PortScope {
    #[default]
    All,
    Tcp,
    Udp,
}

/// Rebuild the index on a sample or filter change, never on hover or scroll.
/// The original snapshot remains intact for monitoring and AI attachments.
#[derive(Debug, Default)]
pub struct PortList {
    query: String,
    scope: PortScope,
    rows: Vec<usize>,
    side: UniformListScrollHandle,
    full: UniformListScrollHandle,
    entered_on: usize,
}

impl PortList {
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn scope(&self) -> PortScope {
        self.scope
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn scroll(&self, fullscreen: bool) -> &UniformListScrollHandle {
        if fullscreen { &self.full } else { &self.side }
    }

    fn reset_scroll(&mut self) {
        self.entered_on = 0;
        for handle in [&self.side, &self.full] {
            handle.scroll_to_item_strict(0, ScrollStrategy::Top);
        }
    }

    /// The details of a chosen port shorten the list. Carry the visible row across
    /// surfaces, since copying the same pixel offset would jump to another port.
    fn first_row(&self, fullscreen: bool) -> usize {
        let scroll = self.scroll(fullscreen).0.borrow();
        if let Some(target) = scroll.deferred_scroll_to_item {
            return target.item_index;
        }
        let Some(size) = scroll.last_item_size else {
            return 0;
        };
        if self.rows.is_empty() || size.contents.height <= Pixels::ZERO {
            return 0;
        }
        let row_height = size.contents.height / self.len() as f32;
        (-scroll.base_handle.offset().y / row_height).floor() as usize
    }

    pub(super) fn enter_fullscreen(&mut self) {
        self.entered_on = self.first_row(false);
        self.full
            .scroll_to_item_strict(self.entered_on, ScrollStrategy::Top);
    }

    pub(super) fn leave_fullscreen(&mut self) {
        let top = self.first_row(true);
        // A taller viewport may have clamped the scroll at the end. In that
        // case restore the exact position in the dock unless the user moved.
        let handle = &self.full.0.borrow().base_handle;
        let at_end = (-handle.offset().y - handle.max_offset().height).abs()
            < gpui::px(super::SCROLL_TOLERANCE);
        if top != self.entered_on && !(top < self.entered_on && at_end) {
            self.side.scroll_to_item_strict(top, ScrollStrategy::Top);
        }
    }
}

/// What tells one listening socket from another between samples.
pub type PortKey = (&'static str, String, u16, Option<u32>);

pub fn port_key(entry: &NetworkPortEntry) -> PortKey {
    (
        entry.protocol.label(),
        entry.local_address.clone(),
        entry.local_port,
        entry.pid,
    )
}

impl SessionMonitorState {
    pub fn set_port_filter(&mut self, query: String, scope: PortScope) {
        if self.port_list.query == query && self.port_list.scope == scope {
            return;
        }
        self.port_list.query = query;
        self.port_list.scope = scope;
        self.port_list.reset_scroll();
        self.index_ports();
    }

    pub fn port_at(&self, row: usize) -> Option<&NetworkPortEntry> {
        self.ports.data()?.get(*self.port_list.rows.get(row)?)
    }

    /// The row of the chosen port, while the filter shows it.
    pub fn selected_port_row(&self) -> Option<usize> {
        let key = self.selected_port.as_ref()?;
        (0..self.port_list.len())
            .find(|&row| self.port_at(row).is_some_and(|port| port_key(port) == *key))
    }

    pub(super) fn index_ports(&mut self) {
        let list = &mut self.port_list;
        list.rows.clear();
        let Some(snapshot) = self.ports.data() else {
            return;
        };
        let query = list.query.to_lowercase();
        let words: Vec<_> = query.split_whitespace().collect();
        // Sockets sharing one address and owner (`SO_REUSEPORT`) read exactly alike: one row
        // stands for them, so a chosen row is always a single one.
        let mut seen = HashSet::new();
        for (index, entry) in snapshot.iter().enumerate() {
            if !words.is_empty() {
                let text = format!(
                    "{} {} {} {} {}",
                    entry.protocol.label(),
                    format_socket_endpoint(&entry.local_address, entry.local_port),
                    entry.state,
                    entry.pid.map(|pid| pid.to_string()).unwrap_or_default(),
                    entry.process_name.as_deref().unwrap_or_default(),
                )
                .to_lowercase();
                if !words.iter().all(|word| text.contains(word)) {
                    continue;
                }
            }
            let scope = if entry.protocol.is_tcp() {
                PortScope::Tcp
            } else {
                PortScope::Udp
            };
            if (list.scope == PortScope::All || list.scope == scope) && seen.insert(port_key(entry))
            {
                list.rows.push(index);
            }
        }
    }
}
