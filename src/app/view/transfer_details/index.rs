//! Display order for the two views of one transfer queue.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Filter {
    #[default]
    All,
    Active,
    Conflict,
    Failed,
    Finished,
}

impl Filter {
    pub(super) const ALL: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::Conflict,
        Self::Failed,
        Self::Finished,
    ];

    fn of(task: &Transfer, transfers: &TransferViews) -> Self {
        match task.state() {
            TransferState::AwaitingOverwrite { .. }
                if transfers.pending_decision(task).is_none() =>
            {
                Self::Conflict
            }
            TransferState::Failed { .. } => Self::Failed,
            TransferState::Completed { .. } | TransferState::Cancelled { .. } => Self::Finished,
            _ => Self::Active,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) id: TransferId,
    /// Offset in the workspace snapshot.
    pub(super) item: usize,
    /// Offset before filtering, local to the session for a strip.
    pub(super) index: usize,
}

#[derive(Default)]
pub(super) struct Index {
    pub(super) query: String,
    pub(super) filter: Filter,
    pub(super) counts: [usize; Filter::ALL.len()],
    shape: Vec<(TransferId, Filter)>,
    center: Rc<[Row]>,
    strips: HashMap<SessionId, Rc<[Row]>>,
}

impl Index {
    /// A byte count or speed update must not repeat a search across every path.
    pub(super) fn update_shape(&mut self, items: &[Transfer], transfers: &TransferViews) -> bool {
        let shape = items
            .iter()
            .map(|task| (task.id(), Filter::of(task, transfers)));
        if self.shape.iter().copied().eq(shape.clone()) {
            return false;
        }
        self.shape.clear();
        self.shape.extend(shape);
        true
    }

    pub(super) fn is_conflict(&self, row: &Row) -> bool {
        self.shape[row.item].1 == Filter::Conflict
    }

    pub(super) fn rows(&self, scope: Scope) -> Rc<[Row]> {
        match scope {
            Some(id) => self.strips.get(&id).cloned().unwrap_or_default(),
            None => self.center.clone(),
        }
    }

    pub(super) fn refresh_center(
        &mut self,
        items: &[Transfer],
        hosts: &HashMap<SessionId, String>,
    ) {
        let terms: Vec<_> = self.query.split_whitespace().collect();
        let mut counts = [0; Filter::ALL.len()];
        let mut center = Vec::with_capacity(items.len());
        for (item, task) in items.iter().enumerate() {
            if !terms.is_empty() {
                let host = hosts.get(&task.session()).map_or("", String::as_str);
                let haystack = format!(
                    "{}\n{}\n{}\n{}",
                    task.source(),
                    task.destination(),
                    host,
                    task.protocol().label()
                )
                .to_lowercase();
                if !terms.iter().all(|term| haystack.contains(term)) {
                    continue;
                }
            }
            let kind = self.shape[item].1;
            counts[Filter::All as usize] += 1;
            counts[kind as usize] += 1;
            if self.filter == Filter::All || self.filter == kind {
                center.push(Row {
                    id: task.id(),
                    item,
                    index: item,
                });
            }
        }
        self.counts = counts;
        if self.center.as_ref() != center {
            self.center = center.into();
        }
    }

    pub(super) fn refresh_strips(&mut self, items: &[Transfer]) {
        let mut sessions: HashMap<SessionId, Vec<Row>> = HashMap::new();
        for (item, task) in items.iter().enumerate() {
            let rows = sessions.entry(task.session()).or_default();
            rows.push(Row {
                id: task.id(),
                item,
                index: rows.len(),
            });
        }
        self.strips
            .retain(|session, _| sessions.contains_key(session));
        for (session, mut rows) in sessions {
            // A worker waiting for a decision must stay reachable ahead of newer jobs.
            rows.sort_by_key(|row| !self.is_conflict(row));
            if !self
                .strips
                .get(&session)
                .is_some_and(|old| old.as_ref() == rows)
            {
                self.strips.insert(session, rows.into());
            }
        }
    }
}
