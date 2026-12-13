use super::*;

const NOTE: usize = 31;
const ASSIGN: usize = 32;
const NEW: usize = 33;
const REMOVE: usize = 34;
const GROUP: usize = 100;

struct Menu(HMENU);

impl Menu {
    fn new() -> Result<Self, String> {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return Err("无法创建菜单".into());
        }
        Ok(Self(menu))
    }

    fn add(&self, id: usize, label: &str, flags: u32) {
        unsafe { AppendMenuW(self.0, flags, id, wide(label).as_ptr()) };
    }

    fn show(&self, owner: HWND) -> usize {
        unsafe {
            let mut p = POINT::default();
            let mut rc = RECT::default();
            GetCursorPos(&mut p);
            GetWindowRect(owner, &mut rc);
            if p.x < rc.left || p.x >= rc.right || p.y < rc.top || p.y >= rc.bottom {
                p.x = (rc.left + rc.right) / 2;
                p.y = (rc.top + rc.bottom) / 2;
            }
            TrackPopupMenu(
                self.0,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                p.x,
                p.y,
                0,
                owner,
                null(),
            ) as usize
        }
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.0) };
    }
}

impl Window {
    pub(super) fn row_menu(&mut self, db: &mut History) -> Result<Action, String> {
        let Some(row) = self.view.rows.get(self.view.selected) else {
            return Ok(Action::Handled);
        };
        let menu = Menu::new()?;
        menu.add(
            0,
            &format!("来源：{}", row.source.replace('&', "&&")),
            MF_GRAYED,
        );
        menu.add(0, "", MF_SEPARATOR);
        menu.add(PASTE, "粘贴\tEnter", 0);
        if row.kind != Filter::Images {
            menu.add(PLAIN, "粘贴纯文本\tShift + Enter", 0);
        }
        menu.add(COPY, "复制", 0);
        menu.add(
            FAVORITE,
            if row.favorite {
                "取消收藏"
            } else {
                "收藏"
            },
            0,
        );
        menu.add(PIN, if row.pinned { "取消置顶" } else { "置顶" }, 0);
        menu.add(NOTE, "编辑备注…", 0);
        menu.add(ASSIGN, "移至分组…", 0);
        menu.add(0, "", MF_SEPARATOR);
        if row.kind == Filter::Images {
            menu.add(STICK, "贴图", 0);
            menu.add(OCR, "识别文字", 0);
        } else {
            menu.add(STICK, "便签", 0);
        }
        menu.add(DELETE, "删除…", 0);
        match menu.show(self.hwnd) {
            NOTE => {
                if let Some(note) = prompt::ask(self.hwnd, "编辑备注（留空清除）", &row.note, 4096)?
                {
                    db.set_note(row.id, &note)?;
                    self.refresh(db)?;
                }
            }
            ASSIGN => self.groups(db, true)?,
            cmd => return Ok(self.action(cmd)),
        }
        Ok(Action::Handled)
    }

    pub(super) fn more(&mut self, db: &mut History) -> Result<Action, String> {
        let menu = Menu::new()?;
        menu.add(
            1,
            "当前记录操作…",
            if self.view.rows.is_empty() {
                MF_GRAYED
            } else {
                0
            },
        );
        menu.add(2, "清除搜索", 0);
        menu.add(3, "快捷键", 0);
        menu.add(4, "编辑设置…", 0);
        menu.add(5, "关闭面板\tEsc", 0);
        match menu.show(self.hwnd) {
            1 => return self.row_menu(db),
            2 => {
                unsafe {
                    SetWindowTextW(self.edit, w!(""));
                    SetFocus(self.edit);
                }
                self.search(db)?;
            }
            3 => self.help(),
            4 => return Ok(Action::Settings),
            5 => return Ok(Action::Close),
            _ => {}
        }
        Ok(Action::Handled)
    }

    pub(super) fn help(&self) {
        let keys = "↑ / ↓　选择记录　　PageUp / PageDown　翻页\nEnter / 双击　粘贴　　Shift + Enter　纯文本粘贴\nCtrl + F　搜索内容、来源或备注\nCtrl + 1～5　全部 / 文本 / 图片 / 文件 / 收藏\nShift + F10 / 右键　记录操作\nTab　切换搜索框与卡片　　Esc　关闭面板\n\n选中卡片后：空格贴图或便签，Ctrl + C 复制，Delete 删除。\n右上角图钉固定面板，卡片图钉置顶记录。";
        unsafe { MessageBoxW(self.hwnd, wide(keys).as_ptr(), w!("OPaste · 快捷键"), MB_OK) };
    }

    pub(super) fn groups(&mut self, db: &mut History, assign: bool) -> Result<(), String> {
        let groups = db.groups()?;
        let menu = Menu::new()?;
        let selected = if assign {
            self.view.rows[self.view.selected].group_id
        } else if let Filter::Group(id) = self.view.filter {
            Some(id)
        } else {
            None
        };
        menu.add(
            1,
            if assign {
                "移出分组"
            } else {
                "全部记录"
            },
            0,
        );
        for (index, (id, name)) in groups.iter().enumerate() {
            let flags = if selected == Some(*id) { MF_CHECKED } else { 0 };
            menu.add(GROUP + index, &name.replace('&', "&&"), flags);
        }
        menu.add(0, "", MF_SEPARATOR);
        menu.add(NEW, "新建分组…", 0);
        if !assign && selected.is_some() {
            menu.add(REMOVE, "删除当前分组…", 0);
        }
        match menu.show(self.hwnd) {
            NEW => self.new_group(db, assign),
            REMOVE => {
                if let Some(id) = selected {
                    if self.confirm("删除当前分组？组内记录会保留。") {
                        db.delete_group(id)?;
                        self.select_group(db, None, "", false)?;
                    }
                }
                Ok(())
            }
            1 => self.select_group(db, None, "", assign),
            cmd if cmd >= GROUP => {
                let (id, name) = &groups[cmd - GROUP];
                self.select_group(db, Some(*id), name, assign)
            }
            _ => Ok(()),
        }
    }

    pub(super) fn new_group(&mut self, db: &mut History, assign: bool) -> Result<(), String> {
        let title = if assign {
            "新建分组并移入当前记录"
        } else {
            "新建分组"
        };
        if let Some(name) = prompt::ask(self.hwnd, title, "", 128)? {
            let id = db.create_group(&name)?;
            self.select_group(db, Some(id), name.trim(), assign)?;
        }
        Ok(())
    }

    fn select_group(
        &mut self,
        db: &mut History,
        id: Option<i64>,
        name: &str,
        assign: bool,
    ) -> Result<(), String> {
        if assign {
            db.assign(self.view.rows[self.view.selected].id, id)?;
            return self.refresh(db);
        }
        self.view.load(
            db,
            &self.view.query.clone(),
            id.map_or(Filter::All, Filter::Group),
            0,
        )?;
        self.view.group_name = name.to_owned();
        Ok(())
    }

    pub fn confirm(&self, text: &str) -> bool {
        unsafe {
            MessageBoxW(
                self.hwnd,
                wide(text).as_ptr(),
                w!("OPaste"),
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
            ) == IDYES
        }
    }
}
