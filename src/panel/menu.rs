use super::*;

const NOTE: usize = 31;
const ASSIGN: usize = 32;
const NEW: usize = 33;
const REMOVE: usize = 34;
const COLLECT: usize = 35;
const STOP: usize = 36;
const RENAME: usize = 37;
const CHANGE_ICON: usize = 38;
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
            self.show_at(owner, p)
        }
    }

    fn show_at(&self, owner: HWND, p: POINT) -> usize {
        unsafe {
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
    pub(super) fn preview_menu(
        &self,
        preview: &preview::Preview,
        point: POINT,
    ) -> Result<Action, String> {
        let menu = Menu::new()?;
        let selected = preview.has_selection();
        if !selected {
            menu.add(0, preview.status(), MF_GRAYED);
        }
        menu.add(
            COPY,
            "复制选中文字\tCtrl + C",
            if selected { 0 } else { MF_GRAYED },
        );
        menu.add(0, "", MF_SEPARATOR);
        const ORIGINAL: usize = 1;
        menu.add(ORIGINAL, "复制原图", 0);
        Ok(match menu.show_at(self.hwnd, point) {
            COPY if selected => Action::CopySelection,
            ORIGINAL => Action::Copy(preview.id),
            _ => Action::Handled,
        })
    }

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
            NOTE => self.open_prompt(prompt::Purpose::Note(row.id), &row.note.clone())?,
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
        menu.add(
            2,
            "清除搜索",
            if self.view.query.is_empty() {
                MF_GRAYED
            } else {
                0
            },
        );
        menu.add(6, "分组与自动收集…", 0);
        menu.add(3, "快捷键", 0);
        menu.add(4, "设置…", 0);
        menu.add(0, "", MF_SEPARATOR);
        menu.add(5, "关闭面板", 0);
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
            6 => self.groups(db, false)?,
            _ => {}
        }
        Ok(Action::Handled)
    }

    pub(super) fn help(&self) {
        let keys = "↑ / ↓　选择记录　　PageUp / PageDown　翻页\nEnter / 双击　粘贴　　Shift + Enter　纯文本粘贴\nCtrl + F　搜索内容、来源或备注\nCtrl + 1～5　全部 / 文本 / 图片 / 文件 / 收藏\nShift + F10 / 右键　记录操作\nTab　切换搜索框与卡片\nEsc　依次收起预览、清空搜索、关闭面板\n\n选中卡片后：空格贴图或便签，Ctrl + C 复制，Delete 删除。\n预览大图时：拖选文字，按 Ctrl + C 复制选中部分。\n右上角图钉固定面板，卡片图钉置顶记录。";
        unsafe { MessageBoxW(self.hwnd, wide(keys).as_ptr(), w!("OPaste · 快捷键"), MB_OK) };
    }

    pub(super) fn group_menu(&mut self, db: &mut History, id: i64) -> Result<(), String> {
        let Some(group) = self.view.group(id) else {
            return Ok(());
        };
        let name = group.name.clone();
        let current = group.icon;
        let menu = Menu::new()?;
        menu.add(0, &name.replace('&', "&&"), MF_GRAYED);
        menu.add(0, "", MF_SEPARATOR);
        menu.add(RENAME, "重命名…", 0);
        menu.add(CHANGE_ICON, "更换图标…", 0);
        menu.add(0, "", MF_SEPARATOR);
        menu.add(REMOVE, "删除分组…", 0);
        match menu.show(self.hwnd) {
            RENAME => self.open_prompt(prompt::Purpose::Rename(id), &name),
            CHANGE_ICON => {
                const STYLES: [&str; 8] = [
                    "标签",
                    "对话",
                    "书签",
                    "闪电",
                    "钻石",
                    "纸飞机",
                    "书本",
                    "爱心",
                ];
                let dpi = unsafe { GetDpiForWindow(self.hwnd) };
                // 按声明的逆序释放，保证菜单使用期间所有预览图有效。
                let mut icons = Vec::new();
                let picker = Menu::new()?;
                for (index, label) in STYLES.iter().enumerate() {
                    let command = index + 1;
                    let flags = if index == current as usize {
                        MF_CHECKED
                    } else {
                        0
                    };
                    picker.add(command, label, flags);
                    if let Some(icon) = paint::menu_icon(index as u8, dpi) {
                        let item = MENUITEMINFOW {
                            cbSize: size_of::<MENUITEMINFOW>() as u32,
                            fMask: MIIM_BITMAP,
                            hbmpItem: icon.0,
                            ..Default::default()
                        };
                        unsafe { SetMenuItemInfoW(picker.0, command as u32, 0, &item) };
                        icons.push(icon);
                    }
                }
                let choice = picker.show(self.hwnd);
                if (1..=STYLES.len()).contains(&choice) {
                    db.set_group_icon(id, (choice - 1) as u8)?;
                    self.refresh(db)?;
                }
                Ok(())
            }
            REMOVE => self.remove_group(db, id),
            _ => Ok(()),
        }
    }

    fn remove_group(&mut self, db: &mut History, id: i64) -> Result<(), String> {
        let Some(group) = self.view.group(id) else {
            return Ok(());
        };
        if !self.confirm(&format!(
            "删除分组「{}」？\n组内记录会保留在全部记录中。",
            group.name
        )) {
            return Ok(());
        }
        db.delete_group(id)?;
        if self.view.filter == Filter::Group(id) {
            self.select_group(db, None, false)?;
            self.redraw();
            return Ok(());
        }
        self.refresh(db)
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
        if assign {
            menu.add(NEW, "新建分组并移入…", 0);
        } else if groups.is_empty() {
            menu.add(NEW, "新建分组…", 0);
        } else {
            menu.add(COLLECT, "指定收集分组…", 0);
            if let Some(name) = &self.view.collecting {
                menu.add(
                    STOP,
                    &format!("停止收集到「{}」", name.replace('&', "&&")),
                    0,
                );
            }
            if selected.is_some() {
                menu.add(REMOVE, "删除当前分组…", 0);
            }
        }
        match menu.show(self.hwnd) {
            COLLECT => {
                let target = db.collection_id()?;
                let picker = Menu::new()?;
                picker.add(0, "将之后复制的内容收集到", MF_GRAYED);
                picker.add(0, "", MF_SEPARATOR);
                for (index, (id, name)) in groups.iter().enumerate() {
                    let flags = if target == Some(*id) { MF_CHECKED } else { 0 };
                    picker.add(GROUP + index, &name.replace('&', "&&"), flags);
                }
                let choice = picker.show(self.hwnd);
                if let Some((id, _)) = choice.checked_sub(GROUP).and_then(|i| groups.get(i)) {
                    db.set_collection(Some(*id))?;
                    self.refresh(db)?;
                }
                Ok(())
            }
            STOP => {
                db.set_collection(None)?;
                self.refresh(db)
            }
            NEW => self.new_group(assign),
            REMOVE => {
                if let Some(id) = selected {
                    self.remove_group(db, id)?;
                }
                Ok(())
            }
            1 => self.select_group(db, None, assign),
            cmd if cmd >= GROUP => {
                let (id, _) = &groups[cmd - GROUP];
                self.select_group(db, Some(*id), assign)
            }
            _ => Ok(()),
        }
    }

    pub(super) fn new_group(&mut self, assign: bool) -> Result<(), String> {
        // 截图可能改变列表顺序，提交时不能再按选中位置取记录。
        let move_entry = if assign {
            Some(self.view.rows[self.view.selected].id)
        } else {
            None
        };
        self.open_prompt(prompt::Purpose::Group { move_entry }, "")
    }

    fn open_prompt(&mut self, purpose: prompt::Purpose, initial: &str) -> Result<(), String> {
        if let Some(dialog) = &self.prompt {
            dialog.activate();
            return Ok(());
        }
        let dialog = prompt::Dialog::hidden(self.hwnd, purpose, initial)?;
        dialog.activate();
        self.prompt = Some(dialog);
        Ok(())
    }

    pub(super) fn finish_prompt(&mut self, db: &mut History, save: bool) -> Result<(), String> {
        let Some(dialog) = &self.prompt else {
            return Ok(());
        };
        let mut created = None;
        if save {
            let Some((text, collect)) = dialog.value() else {
                return Ok(());
            };
            match dialog.purpose {
                prompt::Purpose::Note(id) => db.set_note(id, &text)?,
                prompt::Purpose::Rename(id) => db.rename_group(id, &text)?,
                prompt::Purpose::Group { move_entry } => {
                    let id = db.create_configured_group(&text, move_entry, collect)?;
                    created = Some(id);
                }
            }
        }
        let focus = dialog.previous_focus;
        self.prompt = None;
        unsafe {
            if GetActiveWindow() == self.hwnd
                && (focus == self.hwnd || IsChild(self.hwnd, focus) != 0)
            {
                SetFocus(focus);
            }
        }
        if let Some(id) = created {
            self.select_group(db, Some(id), false)?;
            self.redraw();
        } else if save {
            self.refresh(db)?;
        }
        Ok(())
    }

    fn select_group(
        &mut self,
        db: &mut History,
        id: Option<i64>,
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
