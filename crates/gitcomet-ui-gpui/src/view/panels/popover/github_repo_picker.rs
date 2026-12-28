//! The clone dialog's list of the user's GitHub repositories. Picking one
//! fills the dialog's URL field; the listing never holds up the form below it.

use super::picker_nav::PickerNavRows as _;
use super::rows_cache::{self, CachedRows};
use super::{PopoverHost, components, focus_order, input_label};
use crate::theme::AppTheme;
use gitcomet_core::github_cli::{self, GitHubCliError, GitHubRepository};
use gitcomet_core::services::CancellationToken;
use gpui::prelude::*;
use gpui::{Entity, FocusHandle, SharedString, div, px};
use std::rc::Rc;
use std::sync::Arc;

pub(super) const GITHUB_REPO_LIST_MAX_HEIGHT_PX: f32 = 160.0;
/// The search row, its rule and the frame around the list. Every state takes
/// this height, so the fields below stay put when the listing arrives.
const GITHUB_REPO_PICKER_HEIGHT_PX: f32 = GITHUB_REPO_LIST_MAX_HEIGHT_PX + 39.0;

type Listing = Result<Vec<GitHubRepository>, GitHubCliError>;
type Loader = Arc<dyn Fn(&CancellationToken) -> Listing + Send + Sync>;

struct Request {
    cancellation: CancellationToken,
    _task: gpui::Task<()>,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

pub(super) struct GitHubRepositories {
    /// `None` until the first listing finished. Kept between openings, so a
    /// reopened dialog shows the last rows while it refreshes them.
    listing: Option<Listing>,
    revision: u64,
    request: Option<Request>,
    /// `None` in a deterministic runtime, which starts no programs.
    loader: Option<Loader>,
    refresh_focus_handle: FocusHandle,
    pub(super) search_input: Option<Entity<components::TextInput>>,
    pub(super) search_subscription: Option<gpui::Subscription>,
    pub(super) selected_index: Option<usize>,
    rows_cache: rows_cache::RowsCache<String>,
}

impl GitHubRepositories {
    pub(super) fn new(cx: &mut gpui::Context<PopoverHost>) -> Self {
        let loader = crate::ui_runtime::current()
            .launches_applications()
            .then(|| Arc::new(github_cli::list_repositories) as Loader);
        Self {
            listing: None,
            revision: 0,
            request: None,
            loader,
            refresh_focus_handle: focus_order::field(cx),
            search_input: None,
            search_subscription: None,
            selected_index: None,
            rows_cache: rows_cache::RowsCache::default(),
        }
    }

    /// Stops a running listing. The rows of the last one stay.
    pub(super) fn cancel(&mut self) {
        self.request = None;
    }

    fn repositories(&self) -> &[GitHubRepository] {
        match &self.listing {
            Some(Ok(repositories)) => repositories,
            _ => &[],
        }
    }

    /// What stands in for the list while there is nothing to pick from.
    pub(super) fn status(&self) -> Option<SharedString> {
        match &self.listing {
            Some(Ok(repositories)) if !repositories.is_empty() => None,
            _ if self.request.is_some() => Some("Loading repositories...".into()),
            None => Some("Loading repositories...".into()),
            Some(Ok(_)) => Some("No GitHub repositories found for this account.".into()),
            Some(Err(error)) => Some(error.to_string().into()),
        }
    }
}

pub(super) fn load(this: &mut PopoverHost, cx: &mut gpui::Context<PopoverHost>) {
    let Some(loader) = this.github_repositories.loader.clone() else {
        return;
    };
    let cancellation = CancellationToken::new();
    let token = cancellation.clone();
    let task = crate::ui_runtime::run_background_compute(
        cx,
        move || loader(&token),
        |this: &mut PopoverHost, cx, listing| {
            let repositories = &mut this.github_repositories;
            repositories.request = None;
            if repositories.listing.as_ref() != Some(&listing) {
                repositories.listing = Some(listing);
                repositories.revision = repositories.revision.wrapping_add(1);
                repositories.selected_index = None;
            }
            cx.notify();
        },
    );
    this.github_repositories.request = Some(Request {
        cancellation,
        _task: task,
    });
    cx.notify();
}

/// The rows for `query`, or `None` while there is no list to walk.
pub(super) fn cached(this: &PopoverHost, query: &str) -> Option<Rc<CachedRows<String>>> {
    let repositories = this.github_repositories.repositories();
    if repositories.is_empty() {
        return None;
    }
    let key = rows_cache::RowsCacheKey::new(
        rows_cache::RowsCacheOwner::GitHubRepository,
        this.github_repositories.revision,
        query,
    );
    Some(rows_cache::get_or_build(
        &this.github_repositories.rows_cache,
        key,
        |_now| {
            let (items, urls) = repositories
                .iter()
                .map(|repository| (repository_row(repository), repository.url.clone()))
                .unzip();
            (items, urls, None)
        },
    ))
}

fn repository_row(repository: &GitHubRepository) -> components::PickerPromptItem {
    use components::PickerPromptItemPart as Part;
    components::PickerPromptItem::from_parts([
        Part::new(repository.name_with_owner.clone())
            .profile(components::TextTruncationProfile::End),
        Part::separator(" - "),
        Part::new(repository.visibility.label())
            .searchable(false)
            .flexible(false)
            .tooltip(false)
            .dim(),
    ])
}

/// Enter without a highlighted row takes the best match of a typed query.
pub(super) fn submit(
    this: &mut PopoverHost,
    selected: Option<String>,
    query: &str,
    cx: &mut gpui::Context<PopoverHost>,
) {
    let url = selected.or_else(|| {
        (!query.is_empty())
            .then(|| cached(this, query)?.get(0))
            .flatten()
    });
    if let Some(url) = url {
        fill_url(this, url, cx);
    }
}

fn fill_url(this: &mut PopoverHost, url: String, cx: &mut gpui::Context<PopoverHost>) {
    this.clone_repo_url_input
        .update(cx, |input, cx| input.set_text(url, cx));
    cx.notify();
}

pub(super) fn section(this: &mut PopoverHost, cx: &mut gpui::Context<PopoverHost>) -> gpui::Div {
    let theme = AppTheme::current(cx);
    let ui_scale = super::popover_ui_scale(cx);
    let scaled_px = crate::ui_scale::scaler(ui_scale);
    let refresh = this.github_repositories.listing.is_some().then(|| {
        components::Button::new("clone_repo_github_refresh", "Refresh")
            .focus_handle(this.github_repositories.refresh_focus_handle.clone())
            .style(components::ButtonStyle::Subtle)
            .disabled_when(
                this.github_repositories.request.is_some(),
                "Loading repositories...",
            )
            .on_click(theme, cx, |this, _e, _window, cx| load(this, cx))
    });

    let body = match this.github_repositories.status() {
        Some(status) => div()
            .debug_selector(|| "clone_repo_github_status".to_string())
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .px(scaled_px(10.0))
            .border_1()
            .border_color(theme.colors.stroke.subtle)
            .rounded(px(theme.radii.control))
            .text_size(theme.ui_text(12.0))
            .text_color(theme.colors.foreground.secondary)
            .text_center()
            .child(div().min_w(px(0.0)).child(status)),
        None => picker(this, cx),
    };

    div()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pr_2()
                .child(input_label(theme, "Your GitHub repositories"))
                .children(refresh),
        )
        .child(
            div().px_2().pb_1().w_full().min_w(px(0.0)).child(
                div()
                    .w_full()
                    .h(scaled_px(GITHUB_REPO_PICKER_HEIGHT_PX))
                    .child(body),
            ),
        )
}

fn picker(this: &mut PopoverHost, cx: &mut gpui::Context<PopoverHost>) -> gpui::Div {
    let Some(search) = this.github_repositories.search_input.clone() else {
        return div();
    };
    let query = search.read(cx).text().trim().to_string();
    let Some(built) = cached(this, &query) else {
        return div();
    };
    let urls = Rc::clone(&built.payloads);
    let chosen = this.clone_repo_url_input.read(cx).text().trim().to_string();
    let theme = AppTheme::current(cx);
    let ui_scale = super::popover_ui_scale(cx);
    let scaled_px = crate::ui_scale::scaler(ui_scale);
    components::PickerPrompt::new(search, this.picker_prompt_scroll.clone())
        .prebuilt_items(Rc::clone(&built.items), Rc::clone(&built.layout))
        .prebuilt_geometry(built.geometry(ui_scale))
        .marked_index(urls.iter().position(|url| *url == chosen))
        .tooltip_host(this.tooltip_host.clone())
        .empty_text("No matches")
        .max_height(scaled_px(GITHUB_REPO_LIST_MAX_HEIGHT_PX))
        .selected_index(this.github_repositories.selected_index)
        .selected_hint("Enter")
        .attached_list_surface()
        .render(theme, ui_scale, cx, move |this, ix, _e, _window, cx| {
            if let Some(url) = urls.get(ix).cloned() {
                fill_url(this, url, cx);
            }
        })
}

#[cfg(test)]
impl PopoverHost {
    pub(super) fn set_github_listing_for_tests(
        &mut self,
        listing: impl Fn() -> Listing + Send + Sync + 'static,
    ) {
        self.github_repositories.loader = Some(Arc::new(move |_| listing()));
    }
}
