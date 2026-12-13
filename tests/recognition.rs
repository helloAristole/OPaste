#[path = "../src/recognition.rs"]
mod recognition;

use opaste::{Bitmap, OcrWord};
use recognition::{parse_layout, Recognition};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{self, Child, Command, Stdio};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    GetProcessId, OpenProcess, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_SYNCHRONIZE,
};

const LIMIT: Duration = Duration::from_secs(10);

fn image() -> Bitmap {
    Bitmap {
        width: 1024,
        height: 256,
        pixels: [1, 2, 3, 255].repeat(1024 * 256),
    }
}

// 复用测试程序模拟 OCR，不依赖语言包、截图或剪贴板。
#[test]
fn synthetic_ocr() {
    let Ok(mode) = std::env::var("OPASTE_TEST_OCR_MODE") else {
        return;
    };
    let mut output = std::io::stdout().lock();
    match mode.as_str() {
        "owner" => {
            let (_task, child) = start("blocked", LIMIT);
            let pid = unsafe { GetProcessId(child.as_raw_handle()) };
            writeln!(output, "\npid={pid}").unwrap();
            output.flush().unwrap();
            std::io::stdin().read_exact(&mut [0]).unwrap();
            // 跳过所有析构函数，验证系统会关闭作业。
            process::exit(0);
        }
        "blocked" => thread::sleep(Duration::from_secs(60)),
        "failure" => {
            output.write_all(b"private stdout").unwrap();
            eprintln!("private stderr");
            process::exit(1);
        }
        "success" | "invalid" => {
            // 先写满输出管道再读大图，串行收发会卡死。
            output.write_all(&vec![b'x'; 256 * 1024]).unwrap();
            output.flush().unwrap();
            let mut input = Vec::new();
            std::io::stdin().read_to_end(&mut input).unwrap();
            assert_eq!(&input[..8], &[0, 4, 0, 0, 0, 1, 0, 0]);
            assert!(input[8..] == image().pixels);
            if mode == "invalid" {
                output.write_all(&[0xff]).unwrap();
            } else {
                output.write_all("中文\n OPaste \n".as_bytes()).unwrap();
            }
        }
        _ => panic!("未知测试场景"),
    }
    output.flush().unwrap();
    process::exit(0);
}

fn fixture(mode: &str) -> std::io::Result<Child> {
    Command::new(std::env::current_exe()?)
        .args(["--exact", "synthetic_ocr", "--nocapture"])
        .env("OPASTE_TEST_OCR_MODE", mode)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

fn start(mode: &'static str, timeout: Duration) -> (Recognition, OwnedHandle) {
    let (tx, rx) = mpsc::channel();
    let task = Recognition::start_with(image(), timeout, move || {
        let child = fixture(mode)?;
        tx.send(child.as_handle().try_clone_to_owned()?).unwrap();
        Ok(child)
    })
    .unwrap();
    (task, rx.recv_timeout(LIMIT).unwrap())
}

fn finish(task: &mut Recognition) -> Result<String, String> {
    let start = Instant::now();
    loop {
        if let Some(result) = task.poll() {
            return result;
        }
        assert!(start.elapsed() < LIMIT, "未收到识别结果");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn rejects_invalid_images_before_starting_ocr() {
    for (width, height, bytes) in [(0, 1, 0), (1, 1, 3), (1, 1, 5), (u32::MAX, u32::MAX, 0)] {
        let image = Arc::new(Bitmap {
            width,
            height,
            pixels: vec![0; bytes],
        });
        assert!(Recognition::start_layout(Arc::clone(&image)).is_err());
        assert!(Recognition::start(Arc::try_unwrap(image).unwrap()).is_err());
    }
}

fn layout(records: &[(u32, [u32; 4], &[u8])]) -> Vec<u8> {
    let mut bytes = b"OPL1".to_vec();
    bytes.extend_from_slice(&(records.len() as u32).to_le_bytes());
    for &(line, [left, top, right, bottom], text) in records {
        for value in [line, left, top, right, bottom, text.len() as u32] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(text);
    }
    bytes
}

#[test]
fn layout_preserves_engine_order_utf8_and_exclusive_bounds() {
    assert!(parse_layout(&layout(&[]), 80, 40).unwrap().is_empty());
    let bytes = layout(&[
        (0, [0, 0, 10, 20], "中".as_bytes()),
        (0, [12, 0, 78, 20], b"OPaste"),
        (1, [0, 20, 80, 40], b"OCR"),
    ]);
    let words = parse_layout(&bytes, 80, 40).unwrap();
    assert_eq!(words.len(), 3);
    assert_eq!(words[0].text, "中");
    assert_eq!(words[1].text, "OPaste");
    assert_eq!(
        words[2],
        OcrWord {
            line: 1,
            left: 0,
            top: 20,
            right: 80,
            bottom: 40,
            text: "OCR".into(),
        }
    );
}

#[test]
fn layout_rejects_invalid_geometry_line_numbers_and_text() {
    let bounds = [0, 0, 80, 40];
    for invalid in [
        [1, 0, 1, 40],
        [0, 2, 80, 1],
        [0, 0, 81, 40],
        [0, 0, 80, 41],
        [u32::MAX, 0, 80, 40],
        [0, 0, u32::MAX, 40],
    ] {
        assert!(parse_layout(&layout(&[(0, invalid, b"x")]), 80, 40).is_err());
    }
    for lines in [[1, 1, 1], [0, 2, 2], [0, 1, 0], [0, 0, u32::MAX]] {
        let records = lines.map(|line| (line, bounds, &b"x"[..]));
        assert!(parse_layout(&layout(&records), 80, 40).is_err());
    }
    for text in [&b""[..], b"  ", b"\xff", b"a\0b", b"a\nb", &[b'x'; 4097]] {
        assert!(parse_layout(&layout(&[(0, bounds, text)]), 80, 40).is_err());
    }
}

#[test]
fn layout_rejects_bad_header_truncation_trailing_data_and_excessive_counts() {
    let mut valid = layout(&[(0, [0, 0, 1, 1], b"x")]);
    for end in 0..valid.len() {
        assert!(parse_layout(&valid[..end], 1, 1).is_err());
    }
    valid.push(0);
    assert!(parse_layout(&valid, 1, 1).is_err());
    assert!(parse_layout(b"text\0\0\0\0", 1, 1).is_err());
    assert!(parse_layout(b"OPL1\xff\xff\xff\xff", 1, 1).is_err());
    let excessive = layout(&vec![(0, [0, 0, 1, 1], &b"x"[..]); 65_537]);
    assert!(parse_layout(&excessive, 1, 1).is_err());
}

#[test]
#[ignore = "先构建 opaste-ocr，并安装简体中文或英文 OCR 语言包"]
fn real_layout_round_trip_on_synthetic_image() {
    // 每行两组 3 倍点阵 HELLO，直接在内存里生成 BGRA。
    let mut bitmap = Bitmap {
        width: 260,
        height: 120,
        pixels: vec![255; 260 * 120 * 4],
    };
    let glyphs = [
        [17, 17, 17, 31, 17, 17, 17],
        [31, 16, 16, 30, 16, 16, 31],
        [16, 16, 16, 16, 16, 16, 31],
        [16, 16, 16, 16, 16, 16, 31],
        [14, 17, 17, 17, 17, 17, 14],
    ];
    let origins = [(32, 20), (131, 20), (32, 66), (131, 66)];
    for (left, top) in origins {
        for (index, glyph) in glyphs.iter().enumerate() {
            for y in 0..21 {
                for x in 0..15 {
                    if glyph[y / 3] & (16 >> (x / 3)) != 0 {
                        let offset = ((y + top) * 260 + left + index * 18 + x) * 4;
                        bitmap.pixels[offset..offset + 3].fill(0);
                    }
                }
            }
        }
    }
    let image = Arc::new(bitmap);
    let executable = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("opaste-ocr.exe");
    let mut task = Recognition::start_layout_at(Arc::clone(&image), executable).unwrap();
    let start = Instant::now();
    let words = loop {
        if let Some(result) = task.poll_layout() {
            break result.unwrap();
        }
        assert!(start.elapsed() < LIMIT);
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(words.len(), origins.len(), "{words:?}");
    for (index, word) in words.iter().enumerate() {
        assert_eq!(word.line, (index / 2) as u32);
        assert_eq!(word.text.to_ascii_uppercase(), "HELLO");
        // 允许语言包的边缘定位有少量差异，但必须覆盖对应单词的中心。
        let (left, top) = origins[index];
        assert!((word.left..word.right).contains(&(left as i32 + 43)));
        assert!((word.top..word.bottom).contains(&(top as i32 + 10)));
    }
    assert!(task.poll_layout().is_none());
    assert_eq!(Arc::strong_count(&image), 1);
}

#[test]
fn transfers_one_frame_and_preserves_utf8_and_whitespace() {
    let (mut task, _) = start("success", LIMIT);
    let text = finish(&mut task).unwrap();
    // 测试框架会在标准输出开头写入用例名称。
    assert!(text.ends_with("中文\n OPaste \n"));
    assert!(task.poll().is_none());
}

#[test]
fn rejects_invalid_utf8_and_keeps_child_output_private_on_failure() {
    for mode in ["invalid", "failure"] {
        let (mut task, _) = start(mode, LIMIT);
        let message = finish(&mut task).unwrap_err();
        assert!(!message.contains("private"));
        assert!(message.len() < 256);
    }
}

#[test]
fn timeout_kills_blocked_child_without_polling() {
    let (mut task, child) = start("blocked", Duration::from_millis(500));
    let state = unsafe { WaitForSingleObject(child.as_raw_handle(), 5000) };
    assert_eq!(state, WAIT_OBJECT_0);
    assert!(finish(&mut task).unwrap_err().contains("超时"));
}

#[test]
fn polling_is_nonblocking_and_drop_stops_blocked_child() {
    let (mut task, child) = start("blocked", LIMIT);
    assert_eq!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), 100) },
        WAIT_TIMEOUT
    );
    let start = Instant::now();
    assert!(task.poll().is_none());
    drop(task);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), 3000) },
        WAIT_OBJECT_0
    );
}

#[test]
fn exiting_without_drop_stops_blocked_child() {
    let mut owner = fixture("owner").unwrap();
    let output = BufReader::new(owner.stdout.take().unwrap());
    let pid = output
        .lines()
        .find_map(|line| line.unwrap().strip_prefix("pid=")?.parse::<u32>().ok())
        .unwrap();
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(!handle.is_null());
    let child = unsafe { OwnedHandle::from_raw_handle(handle) };
    assert_eq!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), 100) },
        WAIT_TIMEOUT
    );
    owner.stdin.take().unwrap().write_all(&[1]).unwrap();
    assert!(owner.wait().unwrap().success());
    assert_eq!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), 3000) },
        WAIT_OBJECT_0
    );
}
