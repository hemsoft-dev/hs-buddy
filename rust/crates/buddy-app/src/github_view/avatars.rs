//! Session-scoped GitHub avatar image cache with bounded concurrency and
//! SSRF-hardened fetching. Never saves to disk; falls back to `initials_badge`
//! while loading, offline, or when a fetch fails.
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use buddy_core::bookmarks::favicon::Favicon;
use buddy_core::bookmarks::url::validate_url;
use gpui_kit::RenderImage;

use crate::copilot_view::markdown::favicon_to_render_image;

pub(super) const IN_FLIGHT: usize = 6;
const MAX_CACHED_AVATARS: usize = 512;

enum State {
    Waiting,
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

#[derive(Default)]
pub(super) struct AvatarCache {
    states: HashMap<String, State>,
    order: VecDeque<String>,
    queue: VecDeque<String>,
    running: usize,
}

impl AvatarCache {
    /// Queue any unseen validated public avatar URLs and return the batch to fetch now.
    pub fn want<'a>(&mut self, urls: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        for raw in urls {
            let url = raw.trim();
            if !self.states.contains_key(url)
                && validate_url(url)
                    .is_ok_and(|u| u.username().is_empty() && u.password().is_none())
            {
                self.states.insert(url.to_string(), State::Waiting);
                self.queue.push_back(url.to_string());
            }
        }
        self.start()
    }

    /// Record a finished fetch and return the next batch to start.
    pub fn finished(&mut self, url: &str, decoded: Option<Favicon>) -> Vec<String> {
        self.running = self.running.saturating_sub(1);
        match decoded {
            Some(favicon) => {
                self.states.insert(
                    url.to_string(),
                    State::Ready(favicon_to_render_image(favicon)),
                );
                self.order.push_back(url.to_string());
                while self.order.len() > MAX_CACHED_AVATARS {
                    if let Some(oldest) = self.order.pop_front()
                        && !matches!(self.states.get(&oldest), Some(State::Loading))
                    {
                        self.states.remove(&oldest);
                    }
                }
            }
            None => {
                self.states.insert(url.to_string(), State::Failed);
            }
        }
        self.start()
    }

    fn start(&mut self) -> Vec<String> {
        let mut started = Vec::new();
        while self.running < IN_FLIGHT
            && let Some(url) = self.queue.pop_front()
        {
            self.states.insert(url.clone(), State::Loading);
            self.running += 1;
            started.push(url);
        }
        started
    }

    pub fn image(&self, url: &str) -> Option<Arc<RenderImage>> {
        match self.states.get(url) {
            Some(State::Ready(image)) => Some(image.clone()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn insert_ready(&mut self, url: &str, favicon: Favicon) {
        self.states.insert(
            url.to_string(),
            State::Ready(favicon_to_render_image(favicon)),
        );
    }
}

#[cfg(test)]
mod tests {
    use buddy_core::bookmarks::favicon::Format;

    use super::*;

    fn sample_icon() -> Favicon {
        Favicon {
            format: Format::Png,
            image: image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 128, 255])),
        }
    }

    #[test]
    fn avatar_cache_batches_public_urls_and_rejects_internal_or_unsafe_urls() {
        let mut cache = AvatarCache::default();
        let urls = [
            "https://avatars.githubusercontent.com/u/1?v=4",
            "http://127.0.0.1/avatar.png",
            "javascript:alert(1)",
            "https://avatars.githubusercontent.com/u/2?v=4",
        ];
        let started = cache.want(urls);
        assert_eq!(
            started,
            vec![
                "https://avatars.githubusercontent.com/u/1?v=4".to_string(),
                "https://avatars.githubusercontent.com/u/2?v=4".to_string(),
            ]
        );
        assert!(cache.image(urls[0]).is_none());
        assert!(cache.finished(urls[0], Some(sample_icon())).is_empty());
        assert!(cache.image(urls[0]).is_some());
        assert!(cache.finished(urls[3], None).is_empty());
        assert!(cache.image(urls[3]).is_none());
        // Failed URL is not retried within the same session.
        assert!(cache.want([urls[3]]).is_empty());
    }
}
