mod host_pattern;
mod surface;

pub use host_pattern::{HostPattern, HostPatternError};
pub use surface::{
    GatewayQuery, LinkHosts, MediaHosts, Surface, SurfaceError, SurfaceOverrides,
    TransportCompression,
};

pub const SHIM_PROXY_PORT_ENV: &str = "VIBECORD_PROXY_PORT";
pub const SHIM_INTERCEPT_ENV: &str = "VIBECORD_INTERCEPT";
pub const SHIM_TARGET_ROOT_ENV: &str = "VIBECORD_TARGET_ROOT";
pub const SHIM_INJECT_CLIENT_ENV: &str = "VIBECORD_INJECT_CLIENT";
pub const SHIM_SENTINEL_ADDRESS: [u8; 4] = [127, 86, 67, 1];
pub const SHIM_SENTINEL_HOST: &str = "127.86.67.1";
pub const INTERCEPTED_PORT: u16 = 443;
