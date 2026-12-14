use crate::history::History;
use crate::source::Icons;
use crate::tray::{SAVED, WRITE_FAILED};
use opaste::{Clip, Limits};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// 启用时只记住当时的序号，避免将暂停期间的最后一次复制补入历史。
pub struct Watch {
    pub enabled: bool,
    sequence: u32,
    retries: u8,
    session: u64,
}

impl Watch {
    pub fn new(enabled: bool, sequence: u32) -> Self {
        Self {
            enabled,
            sequence,
            retries: 0,
            session: 0,
        }
    }

    /// 清空或切换记录状态后，先前启动的识别任务不能写入新一轮历史。
    pub fn reset(&mut self, enabled: bool, sequence: u32) {
        self.enabled = enabled;
        self.sequence = sequence;
        self.retries = 0;
        self.session = self.session.wrapping_add(1);
    }

    pub fn session(&self) -> u64 {
        self.session
    }

    pub fn can_record(&self, session: u64) -> bool {
        self.enabled && self.session == session
    }

    pub fn changed(&mut self, sequence: u32) -> bool {
        if !self.enabled || sequence == self.sequence {
            return false;
        }
        self.sequence = sequence;
        self.retries = 3;
        true
    }

    pub fn retry(&mut self, sequence: u32) -> bool {
        if self.retries == 0 || sequence != self.sequence {
            return false;
        }
        self.retries -= 1;
        true
    }
}

enum Job {
    // 在接收复制事件时确定收集目标，避免图片编码期间切换分组导致错放。
    Save(Clip, String, Option<i64>),
    SetLimits(Limits),
    Flush(SyncSender<()>),
}

pub struct Writer {
    queue: SyncSender<Job>,
    errors: Receiver<String>,
    thread: JoinHandle<()>,
}

impl Writer {
    pub fn start(mut history: History, hwnd: HWND) -> Result<Self, String> {
        // 每次至多等待一份大图，不能让连续复制堆积几十个未压缩位图。
        let (queue, jobs) = mpsc::sync_channel(1);
        let (report, errors) = mpsc::sync_channel(1);
        let window = hwnd as usize;
        let thread = thread::Builder::new()
            .name("history".into())
            .spawn(move || {
                let mut icons = Icons::default();
                while let Ok(job) = jobs.recv() {
                    match job {
                        Job::Save(clip, path, group) => {
                            let result = if path.is_empty() {
                                history.save_in_group(&clip, "", None, group)
                            } else {
                                let (name, icon) = icons.lookup(&path);
                                history.save_in_group(&clip, &name, icon, group)
                            };
                            if let Err(error) = result {
                                if report.try_send(error).is_ok() {
                                    unsafe { PostMessageW(window as HWND, WRITE_FAILED, 0, 0) };
                                }
                            } else {
                                unsafe { PostMessageW(window as HWND, SAVED, 0, 0) };
                            }
                        }
                        Job::SetLimits(limits) => history.limits = limits,
                        Job::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            queue,
            errors,
            thread,
        })
    }

    pub fn save(&self, clip: Clip) -> Result<(), String> {
        self.save_from(clip, String::new(), None)
    }

    pub fn save_from(&self, clip: Clip, path: String, group: Option<i64>) -> Result<(), String> {
        self.queue
            .try_send(Job::Save(clip, path, group))
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => "历史写入繁忙，本次未记录".into(),
                mpsc::TrySendError::Disconnected(_) => "历史写入线程已停止".into(),
            })
    }

    pub fn error(&self) -> Option<String> {
        self.errors.try_recv().ok()
    }

    /// 与保存请求共用队列，设置变更前已接受的内容仍按旧限制处理。
    pub fn set_limits(&self, limits: Limits) -> Result<(), String> {
        self.queue
            .send(Job::SetLimits(limits))
            .map_err(|_| "写入线程已退出".into())
    }

    /// 清空前等待已接受的写入，防止旧内容在清空后重新出现。
    pub fn flush(&self) -> Result<(), String> {
        let (done, wait) = mpsc::sync_channel(0);
        self.queue
            .send(Job::Flush(done))
            .map_err(|_| "写入线程已退出")?;
        wait.recv().map_err(|_| "写入未完成")?;
        if let Some(error) = self.error() {
            return Err(error);
        }
        Ok(())
    }

    pub fn finish(self) -> Result<(), String> {
        drop(self.queue);
        self.thread.join().map_err(|_| "历史写入线程异常退出")?;
        if let Ok(error) = self.errors.try_recv() {
            return Err(error);
        }
        Ok(())
    }
}
