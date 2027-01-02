pub mod adpcm;
pub mod codec;
pub mod control;
pub mod input;
pub mod udp;

/// Поточна версія дротового протоколу Remo (v2 додає multi-block FEC у байті 21 заголовка UDP).
pub const PROTOCOL_VERSION: u8 = 2;

/// Сервіс mDNS для автовиявлення в локальній мережі.
pub const MDNS_SERVICE_TYPE: &str = "_remo._tcp.local.";

/// Порти за замовчуванням у локальній мережі.
pub const DEFAULT_CONTROL_PORT: u16 = 48900;
pub const DEFAULT_MEDIA_PORT: u16 = 48901;
pub const DEFAULT_FILE_PORT: u16 = 48902;

/// Максимальний розмір повідомлення на TCP control-каналі (1 МіБ) для захисту від OOM.
pub const MAX_CONTROL_FRAME_BYTES: usize = 1024 * 1024;
