//! Core foundations for Kodai: paths, configuration, and bounded logging.

#![forbid(unsafe_code)]

pub mod config;
pub mod logging;
pub mod paths;

pub use config::{CliOverrides, Config, ConfigError, EnvOverrides, Mode};
pub use logging::{init_logging, LogConfig, LogFormat, LoggingError, LoggingGuard};
pub use paths::{PathEnvOverrides, PathError, PathOpts, Paths};
