//! PCIe discovery against a synthetic sysfs tree (two root complexes, a GPU behind a
//! bridge, a GPU audio function, a dual-port NIC with one linked port, a BMC VGA and an
//! identity-mapped device).
use amd_pcm::pcie::{discover_from, discover_with, DevKind, IommuMode, Options, PciIds};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

fn w(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}

struct Dev<'a> {
    path: &'a str, // under devices/
    class: &'a str,
    vendor: &'a str,
    device: &'a str,
    link: Option<(&'a str, &'a str)>,
    group: Option<&'a str>,
    iommu: Option<&'a str>,
    net: &'a [&'a str],
}

fn add(sys: &Path, d: &Dev) {
    let dir = sys.join("devices").join(d.path);
    let bdf = dir.file_name().unwrap().to_str().unwrap().to_string();
    w(&dir.join("class"), d.class);
    w(&dir.join("vendor"), d.vendor);
    w(&dir.join("device"), d.device);
    w(&dir.join("numa_node"), "-1\n");
    if let Some((speed, width)) = d.link {
        for p in ["current", "max"] {
            w(&dir.join(format!("{p}_link_speed")), speed);
            w(&dir.join(format!("{p}_link_width")), width);
        }
    }
    if let Some(g) = d.group {
        w(&dir.join("iommu_group/type"), g);
    }
    for n in d.net {
        fs::create_dir_all(dir.join("net").join(n)).unwrap();
    }
    if let Some(u) = d.iommu {
        let p = sys.join("class/iommu").join(u).join("devices");
        fs::create_dir_all(&p).unwrap();
        symlink(&dir, p.join(&bdf)).unwrap();
    }
    let bus = sys.join("bus/pci/devices");
    fs::create_dir_all(&bus).unwrap();
    symlink(&dir, bus.join(&bdf)).unwrap();
}

fn tree() -> PathBuf {
    let sys = std::env::temp_dir().join(format!("amd-pcm-sysfs-{}", std::process::id()));
    let _ = fs::remove_dir_all(&sys);
    // upstream bridge for the 4090 is only Gen3 x16 → capacity must be limited by it
    w(
        &sys.join("devices/pci0000:40/0000:40:01.1/max_link_speed"),
        "8.0 GT/s PCIe\n",
    );
    w(
        &sys.join("devices/pci0000:40/0000:40:01.1/max_link_width"),
        "16\n",
    );
    let devs = [
        Dev {
            path: "pci0000:40/0000:40:01.1/0000:41:00.0",
            class: "0x030000",
            vendor: "0x10de",
            device: "0x2684",
            link: Some(("16.0 GT/s PCIe\n", "16\n")),
            group: Some("DMA-FQ\n"),
            iommu: Some("ivhd1"),
            net: &[],
        },
        Dev {
            path: "pci0000:40/0000:40:01.1/0000:41:00.1",
            class: "0x040300",
            vendor: "0x10de",
            device: "0x22ba",
            link: None,
            group: Some("DMA-FQ\n"),
            iommu: Some("ivhd1"),
            net: &[],
        },
        Dev {
            path: "pci0000:20/0000:20:01.1/0000:24:00.0",
            class: "0x020000",
            vendor: "0x8086",
            device: "0x1563",
            link: Some(("8.0 GT/s PCIe\n", "4\n")),
            group: Some("DMA\n"),
            iommu: Some("ivhd2"),
            net: &["eth0"],
        },
        Dev {
            path: "pci0000:20/0000:20:01.1/0000:24:00.1",
            class: "0x020000",
            vendor: "0x8086",
            device: "0x1563",
            link: Some(("8.0 GT/s PCIe\n", "4\n")),
            group: Some("identity\n"),
            iommu: Some("ivhd2"),
            net: &["eth1"],
        },
        Dev {
            path: "pci0000:20/0000:20:03.1/0000:29:00.0",
            class: "0x030000",
            vendor: "0x1a03",
            device: "0x2000",
            link: Some(("5.0 GT/s PCIe\n", "1\n")),
            group: Some("DMA\n"),
            iommu: Some("ivhd2"),
            net: &[],
        },
        Dev {
            path: "pci0000:00/0000:00:01.1/0000:01:00.0",
            class: "0x120000",
            vendor: "0x1002",
            device: "0x74a1",
            link: Some(("32.0 GT/s PCIe\n", "16\n")),
            group: None,
            iommu: None,
            net: &[],
        },
    ];
    for d in &devs {
        add(&sys, d);
    }
    w(&sys.join("class/net/eth0/speed"), "10000\n");
    w(&sys.join("class/net/eth1/speed"), "-1\n");
    sys
}

const IDS: &str = "10de  NVIDIA Corporation\n\t2684  AD102 [GeForce RTX 4090]\n8086  Intel Corporation\n\t1563  Ethernet Controller X550\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t74a1  Aqua Vanjaram [Instinct MI300X]\n";

#[test]
fn discovers_gpus_nics_and_accelerators() {
    let sys = tree();
    let ids = PciIds::from_text(IDS);
    let d = discover_from(&sys, &ids);
    let bdfs: Vec<&str> = d.iter().map(|x| x.bdf.as_str()).collect();
    // audio function and BMC VGA are not listed
    assert_eq!(
        bdfs,
        [
            "0000:01:00.0",
            "0000:24:00.0",
            "0000:24:00.1",
            "0000:41:00.0"
        ]
    );

    let gpu = d.iter().find(|x| x.bdf == "0000:41:00.0").unwrap();
    assert_eq!(gpu.kind, DevKind::Gpu);
    assert_eq!(gpu.name, "GeForce RTX 4090");
    assert_eq!(gpu.root, "0000:40");
    assert_eq!(gpu.iommu, Some(1));
    assert_eq!(gpu.iommu_mode, IommuMode::Translated);
    assert_eq!(gpu.requester_id(), 0x4100);
    // device can do Gen4 x16 but the slot is Gen3 x16
    assert_eq!(gpu.capacity_label(), "G3x16");
    assert!((gpu.capacity_bps().unwrap() / 1e9 - 15.75).abs() < 0.01);

    let nic0 = d.iter().find(|x| x.bdf == "0000:24:00.0").unwrap();
    assert_eq!(nic0.kind, DevKind::Nic);
    assert_eq!(nic0.display(), "eth0");
    assert_eq!(nic0.port_speed_mbps, Some(10000));
    assert_eq!(nic0.capacity_label(), "10GbE");
    assert_eq!(nic0.capacity_bps(), Some(1.25e9)); // port slower than the Gen3 x4 link
    assert_eq!(nic0.requester_id(), 0x2400);

    let nic1 = d.iter().find(|x| x.bdf == "0000:24:00.1").unwrap();
    assert_eq!(nic1.iommu_mode, IommuMode::Identity);
    assert_eq!(nic1.port_speed_mbps, None); // no link
    assert_eq!(nic1.requester_id(), 0x2401);

    let acc = d.iter().find(|x| x.bdf == "0000:01:00.0").unwrap();
    assert_eq!(acc.kind, DevKind::Accel);
    assert_eq!(acc.name, "Instinct MI300X");
    assert_eq!(acc.iommu, None);
    assert_eq!(acc.iommu_mode, IommuMode::None);
    assert_eq!(acc.capacity_label(), "G5x16");

    let with_bmc = discover_with(&sys, &ids, &Options { include_bmc: true });
    assert!(with_bmc.iter().any(|x| x.bdf == "0000:29:00.0"));
    let _ = fs::remove_dir_all(&sys);
}
