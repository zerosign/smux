use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Mutex;

static LOG_MUTEX: Mutex<()> = Mutex::new(());

pub fn log_msg(msg: &str) {
    let _guard = match LOG_MUTEX.lock() {
        Ok(g) => g,
        Err(_) => return,
    };

    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/smux.log")
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(f, "[smux {:>13}] {}", now, msg);
    }
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        $crate::log::log_msg(&format!($($arg)*))
    };
}
