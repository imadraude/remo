use std::collections::HashMap;

use remo_proto::codec::VideoCodec;
use remo_proto::MDNS_SERVICE_TYPE;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use tracing::{info, warn};

use crate::config::HostConfig;

/// Утримує активну mDNS-реєстрацію хоста `_remo._tcp.local.`.
pub struct DiscoveryAdvertiser {
    daemon: ServiceDaemon,
    fullname: String,
}

impl DiscoveryAdvertiser {
    pub fn start(
        cfg: &HostConfig,
        hw_encoders: &[VideoCodec],
        has_gamepad: bool,
    ) -> Result<Self, mdns_sd::Error> {
        let daemon = ServiceDaemon::new()?;
        let codecs_txt = hw_encoders
            .iter()
            .map(|c| c.as_txt_token())
            .collect::<Vec<_>>()
            .join(",");

        let mut props = HashMap::new();
        props.insert("id".to_string(), cfg.device_id.clone());
        props.insert("name".to_string(), cfg.device_name.clone());
        props.insert("ver".to_string(), remo_proto::PROTOCOL_VERSION.to_string());
        props.insert("ctl_port".to_string(), cfg.control_port.to_string());
        props.insert("media_port".to_string(), cfg.media_port.to_string());
        props.insert("file_port".to_string(), cfg.file_port.to_string());
        props.insert("codecs".to_string(), codecs_txt);
        props.insert(
            "caps".to_string(),
            if has_gamepad {
                "audio,input,gamepad,clip,files,media,notify".to_string()
            } else {
                "audio,input,clip,files,media,notify".to_string()
            },
        );

        let host_label = format!("{}.local.", sanitize_mdns_label(&cfg.device_name));
        let instance_name = format!(
            "Remo-{}",
            &cfg.device_id.chars().take(8).collect::<String>()
        );
        let service = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &instance_name,
            &host_label,
            "",
            cfg.control_port,
            props,
        )?
        .enable_addr_auto();

        let fullname = service.get_fullname().to_string();
        daemon.register(service)?;
        info!(service = %fullname, port = cfg.control_port, "mDNS advertisement active");
        Ok(Self { daemon, fullname })
    }
}

impl Drop for DiscoveryAdvertiser {
    fn drop(&mut self) {
        if let Err(err) = self.daemon.unregister(&self.fullname) {
            warn!(error = %err, "failed to unregister mDNS service");
        }
        let _ = self.daemon.shutdown();
    }
}

fn sanitize_mdns_label(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('-');
    if trimmed.is_empty() {
        "remo-pc".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}
