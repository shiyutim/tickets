use std::{
    fs::{self, File, OpenOptions},
    io,
    path::Path,
};

pub const CHECK_ORDER: &str = "订单结果未确认，请先在会员购官方订单页核对，再手动确认已核对";

pub struct SubmissionGuard(File);

impl SubmissionGuard {
    fn open(path: &Path) -> Result<Self, String> {
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory).map_err(|_| "无法创建会员购订单状态目录")?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|_| "无法打开会员购订单状态文件")?;
        file.try_lock()
            .map_err(|_| "会员购已有一笔提交在途，请等待其结束")?;
        Ok(Self(file))
    }

    pub fn pending(path: &Path) -> Result<bool, String> {
        match fs::metadata(path) {
            Ok(info) => Ok(info.len() != 0),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err("无法读取会员购订单状态".into()),
        }
    }

    pub fn start<R>(path: &Path, send: impl FnOnce() -> R) -> Result<(Self, R), String> {
        Self::start_with(path, Self::persist, send)
    }

    fn start_with<R>(
        path: &Path,
        persist: impl FnOnce(&File, &Path) -> io::Result<()>,
        send: impl FnOnce() -> R,
    ) -> Result<(Self, R), String> {
        let guard = Self::open(path)?;
        if guard
            .0
            .metadata()
            .map_err(|_| "无法读取会员购订单状态")?
            .len()
            != 0
        {
            return Err(CHECK_ORDER.into());
        }
        persist(&guard.0, path).map_err(|_| "无法保存会员购提交状态，任务已停止")?;
        Ok((guard, send()))
    }

    fn persist(file: &File, path: &Path) -> io::Result<()> {
        file.set_len(1)?;
        file.sync_all()?;
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            File::open(parent)?.sync_all()?;
        }
        #[cfg(not(unix))]
        let _ = path;
        Ok(())
    }

    pub fn confirmed(self) -> Result<(), String> {
        self.0
            .set_len(0)
            .and_then(|()| self.0.sync_all())
            .map_err(|_| "无法清除会员购订单状态，请在官方订单页核对")
            .map_err(Into::into)
    }

    pub fn acknowledge(path: &Path) -> Result<(), String> {
        Self::open(path)?.confirmed()
    }
}

impl Drop for SubmissionGuard {
    fn drop(&mut self) {
        // A forked child can keep the descriptor open briefly before exec.
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_write_or_flush_never_invokes_the_sender() {
        let path =
            std::env::temp_dir().join(format!("tickets-bili-write-failure-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        let result = SubmissionGuard::start_with(
            &path,
            |file, _| {
                file.set_len(1)?;
                Err(io::Error::other("injected flush failure"))
            },
            || panic!("the sender must not run if persistence fails"),
        );
        assert_eq!(
            result.err().as_deref(),
            Some("无法保存会员购提交状态，任务已停止")
        );
        assert!(SubmissionGuard::pending(&path).unwrap());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn unfinished_submission_blocks_other_submissions_and_survives_reopen() {
        let path = std::env::temp_dir().join(format!("tickets-bili-guard-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        let (active, ()) = SubmissionGuard::start(&path, || ()).unwrap();
        assert!(SubmissionGuard::start(&path, || ()).is_err());
        assert!(SubmissionGuard::acknowledge(&path).is_err());
        drop(active);
        assert_eq!(
            SubmissionGuard::start(&path, || ()).err().as_deref(),
            Some(CHECK_ORDER)
        );
        assert!(SubmissionGuard::pending(&path).unwrap());
        SubmissionGuard::acknowledge(&path).unwrap();
        let (guard, ()) = SubmissionGuard::start(&path, || ()).unwrap();
        guard.confirmed().unwrap();
        assert!(!SubmissionGuard::pending(&path).unwrap());
        fs::remove_file(path).unwrap();
    }
}
