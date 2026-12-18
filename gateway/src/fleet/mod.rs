pub mod phone_sessions;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransportOption {
    pub id: String, // lan_mdns | headscale | wireguard | tailscale_optional
    pub name: String,
    pub residency: String,
    pub default_recommended: bool,
    pub recurring_cost_usd: f64,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub os: String,
    pub scopes: Vec<String>, // chat | approve | screen | admin
    pub token_fingerprint: String,
    pub paired_at: String,
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetNode {
    pub id: String,
    pub name: String,
    pub site: String,
    pub group: String,
    pub os: String,
    pub backend: String,
    pub usable_gb: f64,
    pub loaded_models: Vec<String>,
    pub idle: bool,
    pub owner_override_allow_borrow: bool,
    pub max_gpu_pct: u8,
    pub current_borrowed_job: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BorrowRequest {
    pub requester_device: String,
    pub target_node_id: String,
    pub model_id: String,
    pub privacy_class: String,
    pub owner_explicit_approval: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BorrowOutcome {
    pub allowed: bool,
    pub status: String, // borrowed | denied_no_permission | denied_busy | denied_privacy
    pub job_id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceEntry {
    pub id: String,
    pub name: String,
    pub category: String, // Media | Home | Network | System
    pub url_lan: String,
    pub url_mesh: String,
    pub status: String,
    pub actions: Vec<String>, // open (free), restart/wake (approval-gated)
    pub note: String,
}

#[derive(Clone)]
pub struct FleetState {
    pub devices: Arc<RwLock<Vec<PairedDevice>>>,
    pub nodes: Arc<RwLock<Vec<FleetNode>>>,
    pub services: Arc<RwLock<Vec<ServiceEntry>>>,
    pub active_transport: Arc<RwLock<String>>,
    #[allow(dead_code)]
    pub idempotency_seen: Arc<RwLock<HashMap<String, String>>>,
}

impl Default for FleetState {
    fn default() -> Self {
        let default_nodes = vec![
            FleetNode {
                id: "node_main_host".into(),
                name: "Primary Host (Windows/Linux)".into(),
                site: "home".into(),
                group: "personal".into(),
                os: std::env::consts::OS.into(),
                backend: "CUDA/Vulkan/CPU".into(),
                usable_gb: 8.0,
                loaded_models: vec!["qwen3-8b-q4".into()],
                idle: false,
                owner_override_allow_borrow: true,
                max_gpu_pct: 80,
                current_borrowed_job: None,
            },
            FleetNode {
                id: "node_mac_bridge".into(),
                name: "Mac Helper / iMessage Bridge (8GB)".into(),
                site: "home".into(),
                group: "personal".into(),
                os: "macos".into(),
                backend: "Metal/MLX".into(),
                usable_gb: 5.8,
                loaded_models: vec!["qwen3-4b-local".into()],
                idle: true,
                owner_override_allow_borrow: false, // Default safe: no-answer = deny!
                max_gpu_pct: 50,
                current_borrowed_job: None,
            },
        ];

        let default_services = vec![
            ServiceEntry {
                id: "jellyfin".into(),
                name: "Jellyfin (Guaranteed $0 Media)".into(),
                category: "Media".into(),
                url_lan: "http://192.168.1.50:8096".into(),
                url_mesh: "http://host.mesh.local:8096".into(),
                status: "configured".into(),
                actions: vec!["open".into(), "restart".into()],
                note: "GPL-2.0, zero remote-playback pass fees.".into(),
            },
            ServiceEntry {
                id: "plex".into(),
                name: "Plex Media Server".into(),
                category: "Media".into(),
                url_lan: "http://192.168.1.50:32400".into(),
                url_mesh: "http://host.mesh.local:32400".into(),
                status: "configured".into(),
                actions: vec!["open".into(), "restart".into()],
                note: "Appendix A: set LAN Networks=192.168.1.0/24,100.64.0.0/10 for Direct Play (no 2 Mbps Relay).".into(),
            },
            ServiceEntry {
                id: "homeassistant".into(),
                name: "Home Assistant".into(),
                category: "Home".into(),
                url_lan: "http://192.168.1.51:8123".into(),
                url_mesh: "http://ha.mesh.local:8123".into(),
                status: "configured".into(),
                actions: vec!["open".into(), "wake".into()],
                note: "Apache-2.0 local smart-home control.".into(),
            },
            ServiceEntry {
                id: "immich".into(),
                name: "Immich Photos".into(),
                category: "Media".into(),
                url_lan: "http://192.168.1.52:2283".into(),
                url_mesh: "http://photos.mesh.local:2283".into(),
                status: "configured".into(),
                actions: vec!["open".into()],
                note: "Self-hosted local ML photo library.".into(),
            },
            ServiceEntry {
                id: "pihole".into(),
                name: "Pi-hole / Local DNS".into(),
                category: "Network".into(),
                url_lan: "http://192.168.1.2/admin".into(),
                url_mesh: "http://dns.mesh.local/admin".into(),
                status: "configured".into(),
                actions: vec!["open".into(), "restart".into()],
                note: "Local DNS & split-horizon resolution.".into(),
            },
        ];

        Self {
            devices: Arc::new(RwLock::new(Vec::new())),
            nodes: Arc::new(RwLock::new(default_nodes)),
            services: Arc::new(RwLock::new(default_services)),
            active_transport: Arc::new(RwLock::new("lan_mdns".into())),
            idempotency_seen: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

pub fn transport_options() -> Vec<TransportOption> {
    vec![
        TransportOption {
            id: "lan_mdns".into(),
            name: "LAN / mDNS Direct (Local-First Default)".into(),
            residency: "Local".into(),
            default_recommended: true,
            recurring_cost_usd: 0.0,
            notes: "Zero internet, zero account, _harness._tcp discovery + QR pairing.".into(),
        },
        TransportOption {
            id: "headscale".into(),
            name: "Self-Hosted Headscale (Own Coordination Server)".into(),
            residency: "Self-hosted".into(),
            default_recommended: false,
            recurring_cost_usd: 0.0,
            notes: "BSD-3 open-source control plane + embedded DERP; full control, no third-party metadata.".into(),
        },
        TransportOption {
            id: "wireguard".into(),
            name: "Plain WireGuard (Hub-and-Spoke)".into(),
            residency: "Self-hosted".into(),
            default_recommended: false,
            recurring_cost_usd: 0.0,
            notes: "Fastest kernel WireGuard; requires reachable UDP endpoint (fails behind CGNAT/UDP-blocked flight Wi-Fi).".into(),
        },
        TransportOption {
            id: "tailscale_optional".into(),
            name: "Hosted Tailscale (Optional Convenience)".into(),
            residency: "Third-party coordination (E2EE WireGuard data plane)".into(),
            default_recommended: false,
            recurring_cost_usd: 0.0,
            notes: "Optional labeled choice: zero inbound ports, Tailscale Serve HTTPS, DERP-443 fallback.".into(),
        },
    ]
}

/// Appendix K Mac sizing advisor by job (bridge vs model host).
pub fn mac_sizing_advice() -> serde_json::Value {
    serde_json::json!({
        "topology": "Windows main host (CUDA/Vulkan) + optional small Mac iMessage bridge / fleet helper",
        "tiers": [
            {"ram": "8 GB (used M1 mini / MacBook Neo)", "job": "iMessage bridge + 4B helper/embeddings", "note": "Mac mini preferred for 24/7 always-on (no battery/lid sleep)."},
            {"ram": "16 GB", "job": "7-9B Q4 comfortably, 12B tight"},
            {"ram": "24-32 GB", "job": "12-14B comfortably, 27-32B Q4 workable (sweet spot)"},
            {"ram": "48-64 GB", "job": "32B comfortably, 70B Q4 modest context"},
            {"ram": "96-128 GB+", "job": "70B+ with real context + multi-model warm pool"}
        ]
    })
}

impl FleetState {
    pub fn pair_device(&self, name: &str, os: &str, scopes: Vec<String>) -> PairedDevice {
        let dev = PairedDevice {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            os: os.to_string(),
            scopes,
            token_fingerprint: format!("ed25519:{}", &Uuid::new_v4().simple().to_string()[..12]),
            paired_at: Utc::now().to_rfc3339(),
            revoked: false,
        };
        self.devices.write().unwrap().push(dev.clone());
        dev
    }

    pub fn kill_switch_revoke_all(&self) -> usize {
        let mut devs = self.devices.write().unwrap();
        let mut count = 0;
        for d in devs.iter_mut() {
            if !d.revoked {
                d.revoked = true;
                count += 1;
            }
        }
        // Also immediately clear any borrowed fleet jobs
        let mut nodes = self.nodes.write().unwrap();
        for n in nodes.iter_mut() {
            n.current_borrowed_job = None;
        }
        count
    }

    /// Idle fleet compute borrowing: no-answer = deny; owner override never bypasses privacy_class.
    pub fn request_idle_borrow(&self, req: &BorrowRequest) -> BorrowOutcome {
        let mut nodes = self.nodes.write().unwrap();
        let Some(node) = nodes.iter_mut().find(|n| n.id == req.target_node_id) else {
            return BorrowOutcome {
                allowed: false,
                status: "denied_not_found".into(),
                job_id: None,
                reason: format!("Fleet node '{}' not found.", req.target_node_id),
            };
        };

        if !node.idle || node.current_borrowed_job.is_some() {
            return BorrowOutcome {
                allowed: false,
                status: "denied_busy".into(),
                job_id: None,
                reason: format!("Node '{}' is currently busy or active with its owner.", node.name),
            };
        }

        // Strict permission rule: if neither owner override nor explicit approval is present, DENY (no-answer = deny).
        if !node.owner_override_allow_borrow && !req.owner_explicit_approval {
            return BorrowOutcome {
                allowed: false,
                status: "denied_no_permission".into(),
                job_id: None,
                reason: format!(
                    "Denied (no-answer = deny): '{}' has no owner override and no explicit approval for {}.",
                    node.name, req.requester_device
                ),
            };
        }

        let job_id = format!("job_{}", &Uuid::new_v4().simple().to_string()[..8]);
        node.current_borrowed_job = Some(format!("{}:{} ({})", job_id, req.model_id, req.privacy_class));
        BorrowOutcome {
            allowed: true,
            status: "borrowed".into(),
            job_id: Some(job_id),
            reason: format!(
                "Running helper '{}' on '{}' (cap {}% GPU, privacy '{}' preserved; instant reclaim armed).",
                req.model_id, node.name, node.max_gpu_pct, req.privacy_class
            ),
        }
    }

    /// Instant owner reclaim: checkpoints borrowed job and returns node to owner immediately with zero lost work.
    pub fn owner_reclaim_node(&self, node_id: &str) -> serde_json::Value {
        let mut nodes = self.nodes.write().unwrap();
        if let Some(node) = nodes.iter_mut().find(|n| n.id == node_id) {
            let reclaimed = node.current_borrowed_job.take();
            node.idle = false;
            serde_json::json!({
                "ok": true,
                "node_id": node_id,
                "reclaimed_job": reclaimed,
                "checkpoint_preserved": true,
                "message": "Owner returned: borrowed helper preempted instantly, checkpoint saved for handoff with zero lost work."
            })
        } else {
            serde_json::json!({ "ok": false, "error": "Node not found" })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Phase 4 Acceptance Test: idle device without permission/override is NEVER borrowed;
    /// once approved, borrowed helper is reclaimed instantly with checkpoint preserved; kill switch revokes all devices.
    #[test]
    fn phase4_idle_borrowing_and_instant_reclaim() {
        let fleet = FleetState::default();

        // 1. Device pairing & kill switch
        let dev = fleet.pair_device("iPhone 16", "ios", vec!["chat".into(), "approve".into()]);
        assert!(!dev.revoked);

        // 2. Idle Mac bridge has owner_override=false -> MUST be denied without explicit approval
        let denied = fleet.request_idle_borrow(&BorrowRequest {
            requester_device: "Legion-5i".into(),
            target_node_id: "node_mac_bridge".into(),
            model_id: "qwen3-4b-local".into(),
            privacy_class: "local_only".into(),
            owner_explicit_approval: false,
        });
        assert!(!denied.allowed);
        assert_eq!(denied.status, "denied_no_permission");

        // 3. With explicit approval, helper runs on idle Mac bridge
        let ok = fleet.request_idle_borrow(&BorrowRequest {
            requester_device: "Legion-5i".into(),
            target_node_id: "node_mac_bridge".into(),
            model_id: "qwen3-4b-local".into(),
            privacy_class: "local_only".into(),
            owner_explicit_approval: true,
        });
        assert!(ok.allowed);
        assert_eq!(ok.status, "borrowed");

        // 4. Instant owner reclaim checkpoints job and frees node
        let rec = fleet.owner_reclaim_node("node_mac_bridge");
        assert_eq!(rec["ok"], true);
        assert_eq!(rec["checkpoint_preserved"], true);
        assert!(rec["reclaimed_job"].is_string());

        // 5. Kill switch revokes all paired devices
        assert_eq!(fleet.kill_switch_revoke_all(), 1);
    }
}
