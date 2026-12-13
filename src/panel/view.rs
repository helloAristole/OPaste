use super::{Action, COPY, DELETE, FAVORITE, OCR, PASTE, PIN, PLAIN, STICK};
use crate::history::History;
use opaste::{Filter, Summary};

const PAGE_SIZE: usize = 30;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Hit {
    Nothing,
    Drag,
    Search,
    PinWindow,
    More,
    Filter(Filter),
    Groups,
    AddGroup,
    Row(usize),
    Copy(usize),
    Favorite(usize),
    Pin(usize),
    Delete(usize),
    Help,
    Prev,
    Next,
}

impl Hit {
    pub(super) fn row(self) -> Option<usize> {
        match self {
            Self::Row(i) | Self::Copy(i) | Self::Favorite(i) | Self::Pin(i) | Self::Delete(i) => {
                Some(i)
            }
            _ => None,
        }
    }
}

/// 只保留当前页。所有行下标（包括鼠标命中）都相对于 rows。
pub(crate) struct View {
    pub rows: Vec<Summary>,
    pub total: usize,
    pub page: usize,
    pub first: usize,
    pub selected: usize,
    pub(super) hover: Hit,
    pub filter: Filter,
    pub group_name: String,
    pub pinned: bool,
    pub query: String,
}

impl View {
    pub fn load(
        &mut self,
        db: &History,
        query: &str,
        filter: Filter,
        page: usize,
    ) -> Result<(), String> {
        // 只在统计和读一页摘要之间保留快照，固定窗口不会长期占住 WAL。
        let (total, page, rows) = db.snapshot(|db| {
            let total = db.count(query, filter)?;
            let page = page.min(total.saturating_sub(1) / PAGE_SIZE);
            Ok((total, page, db.list(query, filter, page)?))
        })?;
        self.rows = rows;
        self.total = total;
        self.page = page;
        self.first = 0;
        self.selected = 0;
        self.hover = Hit::Nothing;
        self.filter = filter;
        self.query = query.to_owned();
        Ok(())
    }

    pub fn refresh(&mut self, db: &History, visible: usize) -> Result<(), String> {
        let selected = self.rows.get(self.selected).map(|row| row.id);
        let (first, index) = (self.first, self.selected);
        self.load(db, &self.query.clone(), self.filter, self.page)?;
        self.selected = self
            .rows
            .iter()
            .position(|row| Some(row.id) == selected)
            .unwrap_or(index);
        self.first = first;
        self.reveal(visible);
        Ok(())
    }

    pub fn reveal(&mut self, visible: usize) {
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.first = self
            .first
            .min(self.rows.len().saturating_sub(visible))
            .min(self.selected);
        if self.selected >= self.first + visible {
            self.first = self.selected + 1 - visible;
        }
    }

    pub fn navigate(&mut self, db: &History, delta: isize, visible: usize) -> Result<(), String> {
        let current = self.page * PAGE_SIZE + self.selected;
        let next = current
            .saturating_add_signed(delta)
            .min(self.total.saturating_sub(1));
        if next / PAGE_SIZE != self.page {
            self.load(db, &self.query.clone(), self.filter, next / PAGE_SIZE)?;
        }
        self.hover = Hit::Nothing;
        self.selected = next % PAGE_SIZE;
        self.reveal(visible);
        Ok(())
    }

    pub fn action(&self, command: usize) -> Option<Action> {
        let row = self.rows.get(self.selected)?;
        let id = row.id;
        Some(match command {
            PASTE => Action::Paste(id),
            PLAIN if row.kind != Filter::Images => Action::Plain(id),
            COPY => Action::Copy(id),
            PIN => Action::Pin(id),
            FAVORITE => Action::Favorite(id),
            STICK => Action::Stick(id),
            OCR if row.kind == Filter::Images => Action::Ocr(id),
            DELETE => Action::Delete(id),
            _ => return None,
        })
    }
}

impl Default for View {
    fn default() -> Self {
        Self {
            rows: vec![],
            total: 0,
            page: 0,
            first: 0,
            selected: 0,
            hover: Hit::Nothing,
            filter: Filter::All,
            group_name: String::new(),
            pinned: false,
            query: String::new(),
        }
    }
}
