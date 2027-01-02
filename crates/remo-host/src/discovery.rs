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
        if let Err(err) = daemon.set_ip_check_interval(30) {
            warn!(error = %err, "failed to raise mDNS IP check interval");
        }
        let codecs_txt = hw_encoders
            .iter()
            .map(|c| c.as_txt_token())
            .collect::<Vec<_>>()
            .join(",");

        let mut props = HashMap::new();
        let safe_name = truncate_utf8_bytes(&cfg.device_name, 200);
        props.insert("id".to_string(), cfg.device_id.clone());
        props.insert("name".to_string(), safe_name);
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
        let instance_id: String = cfg
            .device_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(8)
            .collect();
        let instance_id = if instance_id.is_empty() {
            "host".to_string()
        } else {
            instance_id
        };
        let instance_name = format!("Remo-{instance_id}");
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

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    s[..end].to_string()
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
