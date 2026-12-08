use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

pub const CHECK_ORDER: &str = "订单结果未确认，请先在会员购官方订单页核对，再手动确认已核对";

pub struct SubmissionGuard {
    file: File,
    path: PathBuf,
}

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
        Ok(Self {
            file,
            path: path.to_owned(),
        })
    }

    pub fn pending(path: &Path) -> Result<bool, String> {
        match fs::metadata(path) {
            Ok(info) => Ok(info.len() != 0),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err("无法读取会员购订单状态".into()),
        }
    }

    pub fn status(path: &Path) -> Result<&'static str, String> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok("clear"),
            Err(_) => return Err("无法读取会员购订单状态".into()),
        };
        match file.try_lock_shared() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok("busy"),
            Err(_) => return Err("无法读取会员购订单状态".into()),
        }
        let status = match file.metadata() {
            Ok(info) if info.is_file() => Ok(if info.len() == 0 { "clear" } else { "review" }),
            _ => Err("无法读取会员购订单状态".into()),
        };
        file.unlock().map_err(|_| "无法释放会员购订单状态锁")?;
        status
    }

    pub fn reserve(path: &Path) -> Result<Self, String> {
        let guard = Self::open(path)?;
        guard.ensure_clear()?;
        Ok(guard)
    }

    fn ensure_clear(&self) -> Result<(), String> {
        if self
            .file
            .metadata()
            .map_err(|_| "无法读取会员购订单状态")?
            .len()
            != 0
        {
            return Err(CHECK_ORDER.into());
        }
        Ok(())
    }

    pub fn start<R>(&mut self, send: impl FnOnce() -> R) -> Result<R, String> {
        self.start_with(|guard| guard.write_id().map(|_| ()), send)
    }

    fn start_with<R>(
        &mut self,
        persist: impl FnOnce(&mut Self) -> io::Result<()>,
        send: impl FnOnce() -> R,
    ) -> Result<R, String> {
        self.ensure_clear()?;
        persist(self).map_err(|_| "无法保存会员购提交状态，任务已停止")?;
        Ok(send())
    }

    fn write_id(&mut self) -> io::Result<uuid::Uuid> {
        let id = uuid::Uuid::new_v4();
        self.file.rewind()?;
        self.file.write_all(id.as_bytes())?;
        self.file.set_len(16)?;
        self.file.sync_all()?;
        #[cfg(unix)]
        if let Some(parent) = self.path.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(id)
    }

    fn read_id(&mut self) -> io::Result<Option<String>> {
        let id = match self.file.metadata()?.len() {
            0 => return Ok(None),
            16 => {
                let mut bytes = [0; 16];
                self.file.rewind()?;
                self.file.read_exact(&mut bytes)?;
                uuid::Uuid::from_bytes(bytes)
            }
            // Upgrade a legacy or incomplete marker under the lock, without clearing it.
            _ => self.write_id()?,
        };
        Ok(Some(id.to_string()))
    }

    pub fn pending_id(path: &Path) -> Result<Option<String>, String> {
        Self::open(path)?
            .read_id()
            .map_err(|_| "无法读取会员购订单标识".into())
    }

    pub fn confirmed(&mut self) -> Result<(), String> {
        self.file
            .set_len(0)
            .and_then(|()| self.file.sync_all())
            .map_err(|_| "无法清除会员购订单状态，请在官方订单页核对".into())
    }

    pub fn acknowledge(path: &Path, expected_id: &str) -> Result<(), String> {
        let mut guard = Self::open(path)?;
        if guard
            .read_id()
            .map_err(|_| "无法读取会员购订单标识")?
            .as_deref()
            != Some(expected_id)
        {
            return Err("待核对订单已变化，请重新核对当前订单".into());
        }
        guard.confirmed()
    }
}

impl Drop for SubmissionGuard {
    fn drop(&mut self) {
        // A forked child can keep the descriptor open briefly before exec.
        let _ = self.file.unlock();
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
        let mut guard = SubmissionGuard::reserve(&path).unwrap();
        let result = guard.start_with(
            |guard| {
                guard.file.set_len(1)?;
                Err(io::Error::other("injected flush failure"))
            },
            || panic!("the sender must not run if persistence fails"),
        );
        assert_eq!(
            result.err().as_deref(),
            Some("无法保存会员购提交状态，任务已停止")
        );
        assert!(SubmissionGuard::pending(&path).unwrap());
        drop(guard);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn unfinished_submission_blocks_other_submissions_and_survives_reopen() {
        let path = std::env::temp_dir().join(format!("tickets-bili-guard-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        let mut active = SubmissionGuard::reserve(&path).unwrap();
        active.start(|| ()).unwrap();
        assert!(SubmissionGuard::reserve(&path).is_err());
        assert!(SubmissionGuard::acknowledge(&path, "stale").is_err());
        drop(active);
        assert_eq!(
            SubmissionGuard::reserve(&path).err().as_deref(),
            Some(CHECK_ORDER)
        );
        assert!(SubmissionGuard::pending(&path).unwrap());
        let id = SubmissionGuard::pending_id(&path).unwrap().unwrap();
        SubmissionGuard::acknowledge(&path, &id).unwrap();
        let mut guard = SubmissionGuard::reserve(&path).unwrap();
        guard.start(|| ()).unwrap();
        guard.confirmed().unwrap();
        assert!(!SubmissionGuard::pending(&path).unwrap());
        drop(guard);
        fs::remove_file(path).unwrap();
    }
}
