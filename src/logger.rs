use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};

pub struct Logger {
    file: Mutex<File>,
}

impl Logger {
    pub fn new(log_dir: impl AsRef<Path>) -> Result<Self> {
        let log_dir = log_dir.as_ref();
        fs::create_dir_all(log_dir)
            .with_context(|| format!("创建日志目录失败: {}", log_dir.display()))?;

        let ts = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
        let path = log_dir.join(format!("{ts}.log"));
        let mut file =
            File::create(&path).with_context(|| format!("创建日志文件失败: {}", path.display()))?;

        println!("日志文件: {}", path.display());
        let _ = writeln!(file, "日志文件: {}", path.display());

        Ok(Self {
            file: Mutex::new(file),
        })
    }

    pub fn log_line(&self, msg: impl AsRef<str>) {
        let s = msg.as_ref();
        println!("{s}");
        if let Ok(mut f) = self.file.lock() {
            let _ = writeln!(f, "{s}");
            let _ = f.flush();
        }
    }
}

