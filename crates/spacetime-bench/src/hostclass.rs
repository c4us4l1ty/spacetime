//! Host virtualization and container detection for workload evidence.
//!
//! The 4 GB release baseline is a **physical** target machine. A virtual machine, a container, or a
//! CI runner can look exactly like a server from inside `/proc`, so workload evidence produced on
//! one must be refused with a visible reason instead of quietly recorded.
//!
//! This is a classifier, not a boundary. Every signal here is readable by the guest and can be
//! spoofed; the point is to stop accidental evidence laundering (running the workload on the wrong
//! box and calling it the potato), not to defeat a determined adversary. Trust still comes from the
//! out-of-band provenance record and a human reviewer.

use std::fs;

/// A single reason a host was judged virtual, with the evidence that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualizationSignal {
    pub source: String,
    pub detail: String,
}

/// Verdict for the current host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostClass {
    pub virtualized: bool,
    pub signals: Vec<VirtualizationSignal>,
}

impl HostClass {
    pub fn summary(&self) -> String {
        if self.virtualized {
            let joined = self
                .signals
                .iter()
                .map(|signal| format!("{}={}", signal.source, signal.detail))
                .collect::<Vec<_>>()
                .join(",");
            format!("virtual=true signals=[{}]", joined)
        } else {
            "virtual=false signals=[]".to_string()
        }
    }
}

/// Inspect the standard read-only locations for virtualization breadcrumbs.
pub fn detect_host_class() -> HostClass {
    let mut signals = Vec::new();

    if let Some((product, vendor)) = dmi_identity() {
        for needle in [
            "kvm",
            "qemu",
            "vmware",
            "virtualbox",
            "xen",
            "hyper-v",
            "bhyve",
            "bochs",
        ] {
            if product.contains(needle) || vendor.contains(needle) {
                signals.push(VirtualizationSignal {
                    source: "dmi".to_string(),
                    detail: format!("{vendor}/{product}"),
                });
                break;
            }
        }
    }

    if let Some(cpuinfo) = read_optional("/proc/cpuinfo") {
        if cpuinfo.contains(" hypervisor") || cpuinfo.contains("QEMU Virtual CPU") {
            signals.push(VirtualizationSignal {
                source: "cpuinfo".to_string(),
                detail: "hypervisor flag".to_string(),
            });
        }
    }

    if let Some(st) = read_optional("/sys/hypervisor/type") {
        if !st.trim().is_empty() {
            signals.push(VirtualizationSignal {
                source: "hypervisor_type".to_string(),
                detail: st.trim().to_string(),
            });
        }
    }

    if let Some(product) = read_optional("/sys/class/dmi/id/product_name") {
        if product.contains("VirtualBox") || product.contains("VMware") {
            signals.push(VirtualizationSignal {
                source: "dmi_product".to_string(),
                detail: product.trim().to_string(),
            });
        }
    }

    if let Some(container) = read_optional("/run/systemd/container") {
        let trimmed = container.trim();
        if !trimmed.is_empty() && !signals.iter().any(|s| s.source == "container") {
            signals.push(VirtualizationSignal {
                source: "container".to_string(),
                detail: trimmed.to_string(),
            });
        }
    }
    if fs::metadata("/.dockerenv").is_ok() {
        signals.push(VirtualizationSignal {
            source: "container".to_string(),
            detail: ".dockerenv".to_string(),
        });
    }
    if let Some(env) = std::env::var_os("container") {
        if !env.is_empty() {
            signals.push(VirtualizationSignal {
                source: "container_env".to_string(),
                detail: env.to_string_lossy().to_string(),
            });
        }
    }

    HostClass {
        virtualized: !signals.is_empty(),
        signals,
    }
}

fn read_optional(path: &str) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn dmi_identity() -> Option<(String, String)> {
    let product = read_optional("/sys/class/dmi/id/product_name")?;
    let vendor = read_optional("/sys/class/dmi/id/sys_vendor")?;
    Some((
        product.trim().to_ascii_lowercase(),
        vendor.trim().to_ascii_lowercase(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_target_markers_are_rejected_by_the_host_label_rule() {
        for label in [
            "github_actions",
            "actions-runner-7",
            "azure-vm",
            "synthetic-lab",
            "self_test_box",
            "ci_host_02",
            "",
        ] {
            assert!(
                crate::workload::is_non_target_host_label(label),
                "{label} must be refused"
            );
        }
        for label in ["potato-lab", "classroom-a", "lubuntu-dual-core"] {
            assert!(
                !crate::workload::is_non_target_host_label(label),
                "{label} must be allowed"
            );
        }
    }
}
