//! Browser tab state. A tab id doubles as the CEF browser tag routed through
//! the native shell ABI, so ids are never reused for the lifetime of the window.

#[derive(Debug, Clone)]
pub struct Tab {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub page_id: Option<i64>,
    pub last_recorded_url: Option<String>,
    pub bookmarked: bool,
}

impl Tab {
    fn new(id: u64, url: &str) -> Self {
        Self {
            id,
            title: "New tab".into(),
            url: url.into(),
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            page_id: None,
            last_recorded_url: None,
            bookmarked: false,
        }
    }

    pub fn display_title(&self) -> &str {
        if self.title.trim().is_empty() {
            "New tab"
        } else {
            &self.title
        }
    }

    pub fn display_url(&self) -> &str {
        if self.url.is_empty() {
            "about:blank"
        } else {
            &self.url
        }
    }
}

#[derive(Debug, Default)]
pub struct Tabs {
    items: Vec<Tab>,
    active: Option<u64>,
    next_id: u64,
}

impl Tabs {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            active: None,
            next_id: 0,
        }
    }

    pub fn open(&mut self, url: &str) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.items.push(Tab::new(id, url));
        self.active = Some(id);
        id
    }

    pub fn close(&mut self, id: u64) -> Option<u64> {
        let Some(index) = self.items.iter().position(|tab| tab.id == id) else {
            return self.active;
        };
        self.items.remove(index);
        if self.active == Some(id) {
            if self.items.is_empty() {
                self.active = None;
            } else {
                let next = index.min(self.items.len() - 1);
                self.active = Some(self.items[next].id);
            }
        }
        self.active
    }

    pub fn select(&mut self, id: u64) -> bool {
        if self.items.iter().any(|tab| tab.id == id) {
            self.active = Some(id);
            true
        } else {
            false
        }
    }

    pub fn active(&self) -> Option<&Tab> {
        let id = self.active?;
        self.get(id)
    }

    pub fn active_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active?;
        self.get_mut(id)
    }

    pub fn active_id(&self) -> Option<u64> {
        self.active
    }

    pub fn get(&self, id: u64) -> Option<&Tab> {
        self.items.iter().find(|tab| tab.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.items.iter_mut().find(|tab| tab.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Tab> {
        self.items.iter()
    }

    pub fn ids(&self) -> Vec<u64> {
        self.items.iter().map(|tab| tab.id).collect()
    }

    /// Restores a saved session: opens one placeholder tab per entry and
    /// selects `active_index`. Returns `true` when tabs were replaced.
    pub fn restore(&mut self, entries: &[(String, String)], active_index: usize) -> bool {
        if entries.is_empty() {
            return false;
        }
        self.items.clear();
        self.active = None;
        for (url, title) in entries {
            let id = self.open(url);
            if !title.trim().is_empty()
                && let Some(tab) = self.get_mut(id)
            {
                tab.title = title.clone();
            }
        }
        if let Some(id) = self.items.get(active_index).map(|tab| tab.id) {
            self.active = Some(id);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_open_select_close_and_keep_ids_unique() {
        let mut tabs = Tabs::new();
        let first = tabs.open("about:blank");
        let second = tabs.open("https://example.com/");
        let third = tabs.open("https://rust-lang.org/");
        assert_eq!((first, second, third), (1, 2, 3));
        assert_eq!(tabs.active_id(), Some(third));
        assert_eq!(tabs.len(), 3);
        assert!(tabs.select(second));
        assert!(!tabs.select(999));
        assert_eq!(
            tabs.active().map(|tab| tab.url.as_str()),
            Some("https://example.com/")
        );
        assert_eq!(tabs.close(second), Some(third));
        assert_eq!(tabs.active_id(), Some(third));
        assert_eq!(tabs.close(third), Some(first));
        assert_eq!(tabs.active_id(), Some(first));
        assert_eq!(tabs.close(first), None);
        assert!(tabs.is_empty());
        let reopened = tabs.open("about:blank");
        assert_eq!(reopened, 4);
        assert_eq!(tabs.active_id(), Some(reopened));
    }

    #[test]
    fn restore_replaces_tabs_titles_and_active_selection() {
        let mut tabs = Tabs::new();
        tabs.open("about:blank");
        tabs.open("https://old.example/");
        assert!(tabs.restore(
            &[
                ("https://example.com/".to_owned(), "Example".to_owned()),
                ("https://rust-lang.org/".to_owned(), String::new()),
            ],
            1,
        ));
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs.active_id(), tabs.iter().nth(1).map(|tab| tab.id));
        assert_eq!(
            tabs.active().map(|tab| tab.url.as_str()),
            Some("https://rust-lang.org/")
        );
        assert_eq!(
            tabs.iter().next().map(|tab| tab.title.as_str()),
            Some("Example")
        );
        assert!(!tabs.restore(&[], 0));
    }
}
