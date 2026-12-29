use mira::service::{ClipboardMode, ClipboardOptions};

pub use mira::control::DEFAULT_IDLE;
pub use mira::service::IDLE_SECONDS;

pub fn idle_parser() -> clap::builder::RangedU64ValueParser<u64> {
    clap::value_parser!(u64).range(IDLE_SECONDS)
}

#[derive(clap::Args, Clone)]
pub struct Sharing {
    /// 实验性长文本同步（最多 60 KiB，需同时启用 --clipboard）
    #[arg(long, requires = "clipboard")]
    pub long_text: bool,
    /// 实验性单张 PNG 图片同步（需同时启用 --clipboard）
    #[arg(long, requires = "clipboard")]
    pub images: bool,
    /// 实验性单文件收发，仅发送指定目录直属的受支持文件
    #[arg(long, requires = "clipboard", value_name = "DIR")]
    pub files: Option<std::path::PathBuf>,
}

impl Sharing {
    pub fn into_options(self, clipboard: bool) -> ClipboardOptions {
        ClipboardMode::new(clipboard, self.long_text)
            .with_images(self.images)
            .with_files(self.files)
    }
}
