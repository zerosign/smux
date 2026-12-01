use std::fs::OpenOptions;

pub fn init() {
    let mut builder = env_logger::Builder::from_default_env();

    // Default to /tmp/smux.log if SMUX_LOG_FILE is not set to "stderr"
    let target_path =
        std::env::var("SMUX_LOG_FILE").unwrap_or_else(|_| "/tmp/smux.log".to_string());
    if target_path != "stderr" {
        if let Ok(file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target_path)
        {
            builder.target(env_logger::Target::Pipe(Box::new(file)));
        }
    }

    let _ = builder.try_init();
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        log::info!($($arg)*)
    };
}
