//! 面板共用的单行输入框。原生对话框负责 IME、键盘导航、DPI 缩放和控件释放。
use opaste::wide;
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::{
            IsDlgButtonChecked, BST_CHECKED, DRAWITEMSTRUCT, EM_SETCUEBANNER, EM_SETLIMITTEXT,
            ODS_FOCUS, ODS_SELECTED,
        },
        Input::KeyboardAndMouse::{GetFocus, SetFocus},
        WindowsAndMessaging::*,
    },
};

const EDIT: i32 = 100;
const COLLECT: i32 = 101;

pub(super) const RESULT: u32 = WM_APP + 14;
const GROUP_WIDTH: i16 = 184;
const GROUP_HEIGHT: i16 = 82;

#[derive(Clone, Copy)]
pub(super) enum Purpose {
    Group { move_entry: Option<i64> },
    Rename(i64),
    Note(i64),
}

pub(super) struct Dialog {
    pub hwnd: HWND,
    pub purpose: Purpose,
    pub previous_focus: HWND,
}

impl Drop for Dialog {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

impl Dialog {
    pub fn hidden(owner: HWND, purpose: Purpose, initial: &str) -> Result<Self, String> {
        let (title, limit) = match purpose {
            Purpose::Group {
                move_entry: Some(_),
            } => ("新建分组并移入当前记录", 128),
            Purpose::Group { move_entry: None } => ("新建分组", 128),
            Purpose::Rename(_) => ("重命名分组", 128),
            Purpose::Note(_) => ("编辑备注（留空清除）", 4096),
        };
        let layout = template(matches!(purpose, Purpose::Group { .. }));
        unsafe {
            let previous_focus = GetFocus();
            // 不启动嵌套消息循环，托盘热键和剪贴板通知继续由 App 处理。
            let hwnd = CreateDialogIndirectParamW(
                GetModuleHandleW(null()),
                std::ptr::from_ref(&layout).cast(),
                owner,
                Some(dialog_proc),
                limit as LPARAM,
            );
            if hwnd.is_null() {
                return Err(format!(
                    "无法创建输入框：{}",
                    std::io::Error::last_os_error()
                ));
            }
            let dialog = Self {
                hwnd,
                purpose,
                previous_focus,
            };
            let edit = GetDlgItem(hwnd, EDIT);
            if SetWindowTextW(hwnd, wide(title).as_ptr()) == 0
                || SetWindowTextW(edit, edit_text(initial, limit).as_ptr()) == 0
            {
                return Err("无法载入输入内容".into());
            }
            if matches!(purpose, Purpose::Rename(_)) {
                SendMessageW(edit, windows_sys::Win32::UI::Controls::EM_SETSEL, 0, -1);
            }
            Ok(dialog)
        }
    }

    pub fn activate(&self) {
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
            SetFocus(GetDlgItem(self.hwnd, EDIT));
        }
    }

    pub fn owns(&self, hwnd: HWND) -> bool {
        hwnd == self.hwnd || unsafe { IsChild(self.hwnd, hwnd) != 0 }
    }

    pub fn value(&self) -> Option<(String, bool)> {
        unsafe {
            let edit = GetDlgItem(self.hwnd, EDIT);
            let mut text = vec![0; GetWindowTextLengthW(edit) as usize + 1];
            let n = GetWindowTextW(edit, text.as_mut_ptr(), text.len() as i32);
            let value = String::from_utf16_lossy(&text[..n as usize]);
            if matches!(self.purpose, Purpose::Note(_)) {
                return Some((value, false));
            }
            if value.trim().is_empty() {
                SetWindowTextW(edit, wide("").as_ptr());
                SendMessageW(
                    edit,
                    EM_SETCUEBANNER,
                    1,
                    wide("请输入分组名称").as_ptr() as isize,
                );
                SetFocus(edit);
                return None;
            }
            let collect = matches!(self.purpose, Purpose::Group { .. })
                && IsDlgButtonChecked(self.hwnd, COLLECT) == BST_CHECKED;
            Some((value, collect))
        }
    }
}

// WM_SETTEXT 不受 EM_SETLIMITTEXT 限制，初值也按 UTF-16 单元计长。
fn edit_text(initial: &str, limit: usize) -> Vec<u16> {
    let mut text: Vec<_> = initial.encode_utf16().take(limit).collect();
    if matches!(text.last(), Some(0xd800..=0xdbff)) {
        text.pop();
    }
    text.push(0);
    text
}

fn center(owner: RECT, dialog: RECT) -> (i32, i32) {
    let width = dialog.right - dialog.left;
    let height = dialog.bottom - dialog.top;
    (
        owner.left + (owner.right - owner.left - width) / 2,
        owner.top + (owner.bottom - owner.top - height) / 2,
    )
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    match (msg, (w & 0xffff) as i32) {
        (WM_INITDIALOG, _) => {
            let edit = GetDlgItem(hwnd, EDIT);
            let collect = GetDlgItem(hwnd, COLLECT);
            if !collect.is_null() {
                SetWindowTextW(collect, wide("自动收集之后复制的内容").as_ptr());
                SendMessageW(
                    edit,
                    EM_SETCUEBANNER,
                    1,
                    wide("分组名称，如「工作」").as_ptr() as isize,
                );
            }
            SendMessageW(edit, EM_SETLIMITTEXT, l as usize, 0);
            let mut owner = RECT::default();
            let mut dialog = RECT::default();
            if GetWindowRect(GetWindow(hwnd, GW_OWNER), &mut owner) != 0
                && GetWindowRect(hwnd, &mut dialog) != 0
            {
                let (x, y) = center(owner, dialog);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            1
        }
        (WM_CTLCOLORDLG, _) => GetStockObject(WHITE_BRUSH) as isize,
        (WM_CTLCOLORSTATIC, _) => {
            SetBkMode(w as HDC, TRANSPARENT as i32);
            SetTextColor(w as HDC, 0x695448);
            GetStockObject(WHITE_BRUSH) as isize
        }
        (WM_PAINT, _) if !GetDlgItem(hwnd, COLLECT).is_null() => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut area = RECT::default();
            GetClientRect(hwnd, &mut area);
            let x = |v| area.right * v / i32::from(GROUP_WIDTH);
            let y = |v| area.bottom * v / i32::from(GROUP_HEIGHT);
            let saved = SaveDC(dc);
            SelectObject(dc, GetStockObject(DC_PEN));
            SelectObject(dc, GetStockObject(NULL_BRUSH));
            SetDCPenColor(dc, 0xf6aa71);
            RoundRect(dc, x(10), y(8), x(174), y(30), x(7), x(7));
            RestoreDC(dc, saved);
            EndPaint(hwnd, &ps);
            1
        }
        (WM_DRAWITEM, IDOK | IDCANCEL) => {
            let item = &*(l as *const DRAWITEMSTRUCT);
            let dc = item.hDC;
            let saved = SaveDC(dc);
            let primary = item.CtlID == IDOK as u32;
            let pressed = item.itemState & ODS_SELECTED != 0;
            let color = match (primary, pressed) {
                (true, true) => 0xc5491e,
                (true, false) => 0xeb6325,
                (false, true) => 0xeee5dc,
                (false, false) => 0xf9f5f1,
            };
            let mut r = item.rcItem;
            FillRect(dc, &r, GetStockObject(WHITE_BRUSH));
            SelectObject(dc, GetStockObject(DC_BRUSH));
            SelectObject(dc, GetStockObject(DC_PEN));
            SetDCBrushColor(dc, color);
            SetDCPenColor(
                dc,
                if item.itemState & ODS_FOCUS != 0 {
                    0xa1421c
                } else {
                    color
                },
            );
            let radius = (r.bottom - r.top) / 2;
            RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, if primary { 0xffffff } else { 0x493729 });
            let label = if primary { "创建" } else { "取消" };
            DrawTextW(
                dc,
                wide(label).as_ptr(),
                -1,
                &mut r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            RestoreDC(dc, saved);
            1
        }
        (WM_COMMAND, IDOK) => {
            PostMessageW(hwnd, RESULT, IDOK as usize, 0);
            1
        }
        (WM_CLOSE, _) | (WM_COMMAND, IDCANCEL) => {
            PostMessageW(hwnd, RESULT, IDCANCEL as usize, 0);
            1
        }
        _ => 0,
    }
}

// 标准对话框模板中每个控件按 DWORD 对齐，标题含结尾的 NUL。
#[repr(C, align(4))]
struct Item<const N: usize> {
    header: DLGITEMTEMPLATE,
    class: [u16; 2],
    title: [u16; N],
    extra: u16,
}

#[repr(C, align(4))]
struct Template {
    header: DLGTEMPLATE,
    menu_class_title: [u16; 3],
    points: u16,
    font: [u16; 5],
    edit: Item<1>,
    ok: Item<3>,
    cancel: Item<3>,
    collect: Item<1>,
}

fn template(group: bool) -> Template {
    let style = WS_VISIBLE | WS_CHILD | WS_TABSTOP;
    let button = |id: i32, x, flags, title| Item {
        header: DLGITEMTEMPLATE {
            style: style | flags,
            id: id as u16,
            x,
            y: 38,
            cx: 48,
            cy: 16,
            ..Default::default()
        },
        class: [0xffff, 0x80],
        title,
        extra: 0,
    };
    let mut dialog = Template {
        header: DLGTEMPLATE {
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | (DS_MODALFRAME | DS_SETFONT) as u32,
            cdit: 3,
            cx: 220,
            cy: 64,
            ..Default::default()
        },
        menu_class_title: [0; 3],
        points: 10,
        font: ['微' as u16, '软' as u16, '雅' as u16, '黑' as u16, 0],
        edit: Item {
            header: DLGITEMTEMPLATE {
                style: style | WS_BORDER | ES_AUTOHSCROLL as u32,
                id: EDIT as u16,
                x: 10,
                y: 10,
                cx: 200,
                cy: 18,
                ..Default::default()
            },
            class: [0xffff, 0x81],
            title: [0],
            extra: 0,
        },
        ok: button(
            IDOK,
            106,
            BS_DEFPUSHBUTTON as u32,
            ['确' as u16, '定' as u16, 0],
        ),
        cancel: button(IDCANCEL, 162, 0, ['取' as u16, '消' as u16, 0]),
        collect: Item {
            header: DLGITEMTEMPLATE {
                style: style | BS_AUTOCHECKBOX as u32,
                id: COLLECT as u16,
                x: 10,
                y: 34,
                cx: 164,
                cy: 15,
                ..Default::default()
            },
            class: [0xffff, 0x80],
            title: [0],
            extra: 0,
        },
    };
    if group {
        dialog.header.cdit = 4;
        dialog.header.cx = GROUP_WIDTH;
        dialog.header.cy = GROUP_HEIGHT;
        dialog.edit.header.style = style | ES_AUTOHSCROLL as u32;
        dialog.edit.header.x = 16;
        dialog.edit.header.y = 13;
        dialog.edit.header.cx = 152;
        dialog.edit.header.cy = 14;
        dialog.ok = button(
            IDOK,
            128,
            BS_OWNERDRAW as u32,
            ['创' as u16, '建' as u16, 0],
        );
        dialog.cancel = button(
            IDCANCEL,
            76,
            BS_OWNERDRAW as u32,
            ['取' as u16, '消' as u16, 0],
        );
        for item in [&mut dialog.ok, &mut dialog.cancel] {
            item.header.y = 54;
            item.header.cx = 46;
            item.header.cy = 19;
        }
    }
    dialog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_routes_only_its_own_controls_and_keeps_the_draft() {
        let group =
            Dialog::hidden(null_mut(), Purpose::Group { move_entry: None }, "工作").unwrap();
        let note = Dialog::hidden(null_mut(), Purpose::Note(42), "").unwrap();
        unsafe {
            assert!(group.owns(GetDlgItem(group.hwnd, EDIT)));
            assert!(!group.owns(note.hwnd));
            SendMessageW(GetDlgItem(group.hwnd, COLLECT), BM_CLICK, 0, 0);
        }
        assert_eq!(note.value(), Some((String::new(), false)));
        assert_eq!(group.value(), Some(("工作".into(), true)));
    }

    #[test]
    fn template_matches_win32_control_offsets() {
        use std::mem::{align_of, offset_of};
        assert_eq!(align_of::<Template>(), 4);
        assert_eq!(offset_of!(Template, edit), 36);
        assert_eq!(offset_of!(Template, ok), 64);
        assert_eq!(offset_of!(Template, cancel), 96);
        assert_eq!(offset_of!(Template, collect), 128);
    }

    #[test]
    fn hidden_dialog_only_offers_collection_for_groups_and_defaults_to_off() {
        for group in [false, true] {
            let purpose = if group {
                Purpose::Group { move_entry: None }
            } else {
                Purpose::Note(1)
            };
            let dialog = Dialog::hidden(null_mut(), purpose, "").unwrap();
            unsafe {
                let hwnd = dialog.hwnd;
                assert_eq!(IsWindowVisible(hwnd), 0);
                for id in [EDIT, IDOK, IDCANCEL] {
                    assert!(!GetDlgItem(hwnd, id).is_null());
                }
                assert_eq!(!GetDlgItem(hwnd, COLLECT).is_null(), group);
                if group {
                    assert_ne!(IsDlgButtonChecked(hwnd, COLLECT), BST_CHECKED);
                }
            }
        }
    }

    #[test]
    fn preserves_empty_notes_and_whitespace() {
        assert_eq!(edit_text("", 8), [0]);
        assert_eq!(edit_text(" 备注 ", 4), wide(" 备注 "));
    }

    #[test]
    fn respects_edit_limit_without_splitting_surrogate_pairs() {
        assert_eq!(edit_text("组🌱名", 3), wide("组🌱"));
        assert_eq!(edit_text("组🌱名", 2), wide("组"));
        assert_eq!(edit_text("组", 0), [0]);
    }

    #[test]
    fn centers_on_owner_including_negative_screen_coordinates() {
        let owner = RECT {
            left: -800,
            top: 200,
            right: -200,
            bottom: 800,
        };
        let dialog = RECT {
            left: 10,
            top: 20,
            right: 410,
            bottom: 160,
        };
        assert_eq!(center(owner, dialog), (-700, 430));
    }
}
