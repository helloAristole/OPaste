use super::{Action, COPY, DELETE, FAVORITE, OCR, PASTE, PIN, PLAIN, STICK};
use crate::history::{Group, History};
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
    ShowHidden,
    Restore(Filter),
    AddGroup,
    Row(usize),
    Copy(usize),
    Favorite(usize),
    Pin(usize),
    Delete(usize),
    CancelDelete,
    ConfirmDelete,
    ClearRecords,
    ConfirmClear,
    CancelClear,
    MenuSettings,
    CompactCards,
    ClearSearch,
    UndoHide,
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
    pub(super) outdated: Vec<i64>,
    pub total: usize,
    pub page: usize,
    pub first: usize,
    pub selected: usize,
    pub(super) hover: Hit,
    pub(super) deleting: Option<i64>,
    pub(super) delete_focused: bool,
    pub(super) more_open: bool,
    pub(super) more_confirm: bool,
    /// 「显示」的二级菜单。没有隐藏项时不会打开。
    pub(super) show_open: bool,
    pub filter: Filter,
    pub groups: Vec<Group>,
    /// 顶部分类的显示顺序。空表示还没读过保存的顺序，绘制时用原来的默认排列。
    pub bar: Vec<Filter>,
    pub hidden_filters: Vec<Filter>,
    pub collecting: Option<String>,
    pub recording: bool,
    pub pinned: bool,
    pub query: String,
    /// 拖动分类时，指针已经离开图标栏。
    pub(super) drag_outside: bool,
    /// 拖动中准备交换的目标。
    pub(super) drag_swap: Option<Filter>,
    /// 刚刚隐藏的分类，页脚可以撤销。
    pub(super) undo_hide: Option<Filter>,
    /// 可选的较矮卡片。默认关闭。
    pub compact: bool,
}

impl View {
    pub(super) fn group(&self, id: i64) -> Option<&Group> {
        let index = self
            .groups
            .binary_search_by_key(&id, |group| group.id)
            .ok()?;
        self.groups.get(index)
    }

    pub fn load(
        &mut self,
        db: &History,
        query: &str,
        filter: Filter,
        page: usize,
    ) -> Result<(), String> {
        // 只在统计和读一页摘要之间保留快照，固定窗口不会长期占住 WAL。
        let (total, page, (rows, outdated), collecting, groups) = db.snapshot(|db| {
            let total = db.count(query, filter)?;
            let page = page.min(total.saturating_sub(1) / PAGE_SIZE);
            Ok((
                total,
                page,
                db.cached_page(query, filter, page)?,
                db.collection_name()?,
                db.group_details()?,
            ))
        })?;
        self.collecting = collecting;
        self.groups = groups;
        super::arrange_toolbar(self);
        self.rows = rows;
        self.outdated = outdated;
        self.total = total;
        self.page = page;
        self.first = 0;
        self.selected = 0;
        self.hover = Hit::Nothing;
        self.deleting = None;
        self.delete_focused = false;
        self.more_open = false;
        self.more_confirm = false;
        self.show_open = false;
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
            outdated: vec![],
            total: 0,
            page: 0,
            first: 0,
            selected: 0,
            hover: Hit::Nothing,
            deleting: None,
            delete_focused: false,
            more_open: false,
            more_confirm: false,
            show_open: false,
            filter: Filter::All,
            groups: Vec::new(),
            bar: Vec::new(),
            hidden_filters: Vec::new(),
            collecting: None,
            recording: true,
            pinned: false,
            query: String::new(),
            drag_outside: false,
            drag_swap: None,
            undo_hide: None,
            compact: false,
        }
    }
}
