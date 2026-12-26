//! Provider discovery can return thousands of IDs. Keep one immutable snapshot
//! for the list, its keyboard commands and its bulk action. Repainting a row or
//! moving the cursor must not rebuild or clone the catalogue.
use super::{AiModelsFetchState, AiProviderEditor, filter_model_candidates};
use gpui::{App, ScrollStrategy, UniformListScrollHandle};
use shellune_core::{AiBookProblem, AiProviderProblem, MAX_AI_MODELS_PER_PROVIDER, check_ai_model};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

#[derive(Default)]
pub(crate) struct ProviderCatalog {
    cached: RefCell<Option<Rc<ModelChoices>>>,
    pub scroll: UniformListScrollHandle,
    pub cursor: Cell<usize>,
    pub selected_only: bool,
    /// Open a completed discovery only while its button still owns focus.
    pub reveal_on_fetch: bool,
    pub choice_problem: Option<AiBookProblem>,
    pub input_problem: Option<(u64, AiBookProblem)>,
}

pub(crate) struct ModelChoices {
    model_revision: u64,
    filter_revision: Option<u64>,
    selected_only: bool,
    pub total: usize,
    pub visible: Vec<String>,
    pub selected: HashSet<String>,
    pub primary: String,
    pub all_selected: bool,
}

impl ProviderCatalog {
    fn invalidate(&mut self) {
        self.cached.get_mut().take();
    }

    pub fn reset(&mut self) {
        self.invalidate();
        self.selected_only = false;
        self.choice_problem = None;
        self.reveal_on_fetch = false;
        self.move_to(0);
    }

    pub fn move_to(&self, index: usize) {
        let previous = self.cursor.replace(index);
        let alignment = if index > previous {
            ScrollStrategy::Bottom
        } else {
            ScrollStrategy::Top
        };
        self.scroll.scroll_to_item(index, alignment);
    }
}

impl AiProviderEditor {
    pub(crate) fn model_choices(&self, cx: &App) -> Rc<ModelChoices> {
        let filter = self.model_filter.read(cx);
        let model = self.model.read(cx);
        let filter_revision = self.model_dropdown_open.then(|| filter.revision());
        let selected_only = self.model_dropdown_open && self.catalog.selected_only;
        let mut cache = self.catalog.cached.borrow_mut();
        if let Some(rows) = cache.as_ref() {
            if rows.filter_revision != filter_revision || rows.selected_only != selected_only {
                self.catalog.move_to(0);
            } else if rows.model_revision == model.revision() {
                return rows.clone();
            }
        }

        let primary = model.text().trim().to_owned();
        let mut selected: HashSet<_> = self.models.iter().cloned().collect();
        if !primary.is_empty() {
            selected.insert(primary.clone());
        }
        // The original IDs stay available after unchecking, even when the
        // endpoint no longer advertises them. A lone typed ID needs no list.
        let fetched = match &self.models_state {
            Some(AiModelsFetchState::Loaded { models }) => models.as_slice(),
            _ => &[],
        };
        let mut models = Vec::new();
        if !fetched.is_empty() || !self.models.is_empty() || !self.original.models.is_empty() {
            let mut seen = HashSet::new();
            models.extend(
                fetched
                    .iter()
                    .chain(&self.models)
                    .chain(&self.original.models)
                    .chain([&primary])
                    .filter(|id| !id.is_empty() && seen.insert(*id)),
            );
        }
        let total = models.len();
        let query = if self.model_dropdown_open {
            filter.text().trim()
        } else {
            ""
        };
        let visible: Vec<_> = filter_model_candidates(models, query)
            .into_iter()
            .filter(|id| !selected_only || selected.contains(*id))
            .cloned()
            .collect();
        let all_selected = visible.iter().all(|id| selected.contains(id));
        let cursor = self.catalog.cursor.get();
        if cursor >= visible.len() {
            self.catalog.move_to(visible.len().saturating_sub(1));
        }
        let rows = Rc::new(ModelChoices {
            model_revision: model.revision(),
            filter_revision,
            selected_only,
            total,
            visible,
            selected,
            primary,
            all_selected,
        });
        *cache = Some(rows.clone());
        rows
    }

    fn add_models<'a>(
        &mut self,
        ids: impl IntoIterator<Item = &'a str>,
        cx: &mut App,
    ) -> Result<(), AiBookProblem> {
        let primary = self.model.read(cx).text().trim();
        let mut additions = model_additions(primary, &self.models, ids)?.into_iter();
        if primary.is_empty()
            && let Some(id) = additions.next()
        {
            self.model.update(cx, |field, cx| field.set_text(id, cx));
        }
        self.models.extend(additions);
        self.catalog.invalidate();
        self.catalog.choice_problem = None;
        Ok(())
    }

    /// Commas, Chinese punctuation and pasted lines are one edit. Preserve the
    /// field exactly as it was when even one ID cannot be saved.
    pub(crate) fn accept_model_input(&mut self, cx: &mut App) -> bool {
        let field = self.custom_model_input.read(cx);
        let revision = field.revision();
        let raw = field.text().to_owned();
        if raw.trim().is_empty() {
            return true;
        }
        let mut ids = raw
            .split([',', '，', '\n', ';', '；'])
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .peekable();
        let result = if ids.peek().is_none() {
            Err(AiBookProblem::InvalidModel(AiProviderProblem::EmptyModel))
        } else {
            self.add_models(ids, cx)
        };
        self.catalog.input_problem = result.err().map(|problem| (revision, problem));
        let accepted = self.catalog.input_problem.is_none();
        self.custom_model_input.update(cx, |field, cx| {
            field.set_invalid(!accepted, cx);
            if accepted {
                field.set_text("", cx);
            }
        });
        accepted
    }

    pub(crate) fn remove_model(&mut self, id: &str) {
        self.models.retain(|other| other != id);
        self.catalog.invalidate();
        self.catalog.choice_problem = None;
    }

    /// Selecting a different default keeps the old one available in Chat.
    pub(crate) fn choose_model(&mut self, id: &str, toggle: bool, cx: &mut App) {
        self.catalog.choice_problem = None;
        let previous = self.model.read(cx).text().trim().to_owned();
        if id == previous {
            return;
        }
        if toggle {
            if self.models.iter().any(|other| other == id) {
                self.remove_model(id);
            } else {
                self.catalog.choice_problem = self.add_models([id], cx).err();
            }
            return;
        }
        if let Err(problem) = check_ai_model(id) {
            self.catalog.choice_problem = Some(AiBookProblem::InvalidModel(problem));
            return;
        }
        let keep = check_ai_model(&previous).is_ok() && !self.models.contains(&previous);
        if keep
            && self.models.len() >= MAX_AI_MODELS_PER_PROVIDER
            && !self.models.iter().any(|other| other == id)
        {
            self.catalog.choice_problem = Some(AiBookProblem::TooManyModels {
                max: MAX_AI_MODELS_PER_PROVIDER,
            });
            return;
        }
        self.model.update(cx, |field, cx| field.set_text(id, cx));
        self.remove_model(id);
        if keep {
            self.models.push(previous);
        }
    }

    pub(crate) fn toggle_matching_models(&mut self, cx: &mut App) {
        let rows = self.model_choices(cx);
        if rows.all_selected {
            let matches: HashSet<_> = rows.visible.iter().collect();
            self.models.retain(|id| !matches.contains(id));
            self.catalog.invalidate();
            self.catalog.choice_problem = None;
        } else {
            self.catalog.choice_problem = self
                .add_models(rows.visible.iter().map(String::as_str), cx)
                .err();
        }
    }
}

/// Validate the entire change before updating fields. The default model has
/// its own storage slot and does not count towards the additional model limit.
fn model_additions<'a>(
    primary: &str,
    extras: &[String],
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<String>, AiBookProblem> {
    let existing: HashSet<_> = extras.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    let mut additions = Vec::new();
    let capacity = MAX_AI_MODELS_PER_PROVIDER + usize::from(primary.is_empty());
    for id in ids {
        if id == primary || existing.contains(id) || !seen.insert(id) {
            continue;
        }
        check_ai_model(id).map_err(AiBookProblem::InvalidModel)?;
        if extras.len() + additions.len() >= capacity {
            return Err(AiBookProblem::TooManyModels {
                max: MAX_AI_MODELS_PER_PROVIDER,
            });
        }
        additions.push(id.to_owned());
    }
    Ok(additions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_changes_validate_in_order_and_count_only_new_extra_models() {
        let extras = (0..MAX_AI_MODELS_PER_PROVIDER)
            .map(|n| format!("model-{n}"))
            .collect::<Vec<_>>();
        assert_eq!(
            model_additions("", &extras, ["model-0", "new", "new"]).unwrap(),
            ["new"]
        );
        assert_eq!(
            model_additions("a", &extras, ["a", "model-1"]).unwrap(),
            Vec::<String>::new()
        );
        assert!(matches!(
            model_additions("a", &extras, ["new"]),
            Err(AiBookProblem::TooManyModels { .. })
        ));
        assert!(matches!(
            model_additions("", &[], ["valid", "bad\tid"]),
            Err(AiBookProblem::InvalidModel(_))
        ));
    }
}
