//! 面板共用的单行输入框。原生对话框负责 IME、键盘导航、DPI 缩放和控件释放。
use opaste::wide;
use std::cell::Cell;
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    Graphics::Gdi::{GetStockObject, WHITE_BRUSH},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::{EM_SETLIMITTEXT, EM_SETREADONLY},
        Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus},
        WindowsAndMessaging::*,
    },
};

const EDIT: i32 = 100;

// 不把栈指针交给窗口过程，也不跨消息派发持有借用。
thread_local! {
    static OPEN: Cell<bool> = const { Cell::new(false) };
    static INPUT: Cell<Option<(Vec<u16>, Vec<u16>)>> = const { Cell::new(None) };
    static ANSWER: Cell<Option<String>> = const { Cell::new(None) };
}

pub(super) fn ask(
    owner: HWND,
    title: &str,
    initial: &str,
    limit: usize,
) -> Result<Option<String>, String> {
    if OPEN.get() || unsafe { IsWindow(owner) == 0 } {
        return Ok(None);
    }
    OPEN.set(true);
    INPUT.set(Some((wide(title), edit_text(initial, limit))));
    let template = template();
    unsafe {
        let focus = GetFocus();
        // 用系统模态循环禁用并恢复 owner，WM_QUIT 由系统重新投递给外层。
        let status = DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            std::ptr::from_ref(&template).cast(),
            owner,
            Some(dialog_proc),
            limit as LPARAM,
        );
        let error = std::io::Error::last_os_error();
        if GetActiveWindow() == owner && (focus == owner || IsChild(owner, focus) != 0) {
            SetFocus(focus);
        }
        INPUT.take();
        let answer = ANSWER.take();
        OPEN.set(false);
        match status {
            -1 => Err(format!("无法创建输入框：{error}")),
            status if status == IDOK as isize => Ok(answer),
            _ => Ok(None),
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
            let Some((title, initial)) = INPUT.take() else {
                return 0;
            };
            SetWindowTextW(hwnd, title.as_ptr());
            let edit = GetDlgItem(hwnd, EDIT);
            if SetWindowTextW(edit, initial.as_ptr()) == 0 {
                EndDialog(hwnd, -1);
                return 1;
            }
            if l == 0 {
                SendMessageW(edit, EM_SETREADONLY, 1, 0);
            } else {
                SendMessageW(edit, EM_SETLIMITTEXT, l as usize, 0);
            }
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
        (WM_COMMAND, IDOK) => {
            let edit = GetDlgItem(hwnd, EDIT);
            if edit.is_null() {
                return 0;
            }
            let mut text = vec![0; GetWindowTextLengthW(edit) as usize + 1];
            let n = GetWindowTextW(edit, text.as_mut_ptr(), text.len() as i32);
            ANSWER.set(Some(String::from_utf16_lossy(&text[..n as usize])));
            EndDialog(hwnd, IDOK as isize);
            1
        }
        (WM_CLOSE, _) | (WM_COMMAND, IDCANCEL) => {
            EndDialog(hwnd, IDCANCEL as isize);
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
}

fn template() -> Template {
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
    Template {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reentry_does_not_consume_an_empty_submission() {
        OPEN.set(true);
        ANSWER.set(Some(String::new()));
        assert_eq!(ask(null_mut(), "", "", 8), Ok(None));
        assert!(OPEN.replace(false));
        assert_eq!(ANSWER.take(), Some(String::new()));
    }

    #[test]
    fn template_matches_win32_control_offsets() {
        use std::mem::{align_of, offset_of};
        assert_eq!(align_of::<Template>(), 4);
        assert_eq!(offset_of!(Template, edit), 36);
        assert_eq!(offset_of!(Template, ok), 64);
        assert_eq!(offset_of!(Template, cancel), 96);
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
