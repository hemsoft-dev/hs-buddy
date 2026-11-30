//! Electron's PR review prompt editor (`usePRReviewData.ts`, `PromptSection.tsx`):
//! a captured review starts from the saved `copilot.prReviewPromptTemplate`
//! (or the built-in prompt) with `{{prUrl}}` filled in. "Reset to default"
//! restores that prompt and "Use as default" saves the edited one as the
//! template, writing this PR's URL back as `{{prUrl}}`.
use super::ChatView;
use buddy_core::application_settings::LocalEdit;
use buddy_core::copilot_review::{default_prompt, template_from_prompt};
use gpui_kit::base::Disableable;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme, h_flex};
use gpui_kit::{Context, IntoElement, ParentElement, Styled, Window, div};

use crate::settings::Settings;

impl ChatView {
    /// The prompt a captured review starts from and Reset restores.
    fn review_default_prompt(&self, cx: &gpui_kit::App) -> Option<String> {
        let review = self.review.as_ref()?;
        let saved = &Settings::global(cx)
            .config
            .copilot
            .pr_review_prompt_template;
        Some(default_prompt(saved, &review.pull_url()))
    }

    /// Fills the prompt box with the review's default prompt.
    pub(super) fn reset_review_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.review_default_prompt(cx) else {
            return;
        };
        self.prompt
            .update(cx, |state, cx| state.set_value(prompt, window, cx));
        cx.notify();
    }

    /// Saves the edited prompt as the default template; `path` replaces the
    /// configured file in tests. An empty prompt saves nothing.
    pub(super) fn save_review_prompt_at(
        &mut self,
        path: Option<&std::path::Path>,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = &self.review else {
            return;
        };
        let Some(template) =
            template_from_prompt(&self.prompt.read(cx).value(), &review.pull_url())
        else {
            return;
        };
        let edit = LocalEdit::PrReviewPromptTemplate(template);
        let saved = match path {
            Some(path) => Settings::try_update_at(cx, path, |config| edit.apply(config)),
            None => Settings::try_update(cx, |config| edit.apply(config)),
        };
        match saved {
            Ok(()) => {
                self.error = None;
                self.notice = Some("Saved as the default PR review prompt.".into());
            }
            Err(error) => {
                // An earlier success must not stand beside this failure.
                self.notice = None;
                self.error = Some(error.to_string());
            }
        }
        cx.notify();
    }

    /// Reset and Use as default with the prompt's length, shown while a
    /// captured review has not run yet, as Electron's review panel is.
    pub(super) fn review_prompt_actions(
        &self,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        if self.review.is_none() || !self.messages.is_empty() || self.run.is_some() {
            return None;
        }
        let length = self.prompt.read(cx).value().chars().count();
        let disabled = busy || self.review_loading;
        Some(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    Button::new("copilot-review-prompt-reset")
                        .label("Reset to default")
                        .disabled(disabled)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.reset_review_prompt(window, cx)),
                        ),
                )
                .child(
                    Button::new("copilot-review-prompt-save")
                        .label("Use as default")
                        .disabled(disabled || self.prompt.read(cx).value().trim().is_empty())
                        .on_click(
                            cx.listener(|this, _, _, cx| this.save_review_prompt_at(None, cx)),
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{length} chars")),
                )
                .into_any_element(),
        )
    }
}
