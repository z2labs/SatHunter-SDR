//! Decoder parameters the optimiser (`tools/lab/evolve.py`) may change. In the app each is a
//! constant; with the `tune` feature it is read once from SH_TUNE ("name=value,name=value").

/// `tune!("name", default)`: an f64
macro_rules! tune {
    ($name:literal, $default:expr) => {{
        #[cfg(feature = "tune")]
        {
            static V: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
            *V.get_or_init(|| $crate::tune::get($name, $default))
        }
        #[cfg(not(feature = "tune"))]
        {
            const V: f64 = $default;
            V
        }
    }};
}
pub(crate) use tune;

#[cfg(feature = "tune")]
pub fn get(name: &str, default: f64) -> f64 {
    let s = std::env::var("SH_TUNE").unwrap_or_default();
    s.split(',').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == name).and_then(|(_, v)| v.parse().ok()).unwrap_or(default)
}
