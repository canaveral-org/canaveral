//! The cluster network of a test: two nodes, each in a network namespace of
//! its own, joined by a link that carries their mesh addresses. The link is
//! not encrypted; the mesh has its own tests for that.
use super::*;
use std::os::fd::AsRawFd;

const LINK: &str = "move-mesh";

fn ip(arguments: &[&str]) {
    let output = std::process::Command::new("/usr/sbin/ip")
        .args(arguments)
        .output()
        .unwrap();
    assert!(output.status.success(), "ip {arguments:?}: {output:?}");
}

pub(crate) fn networks(installation: Uuid, nodes: [Uuid; 2]) -> [Arc<dyn MoveNetwork>; 2] {
    let meshes = nodes.map(|node| Mesh {
        namespace: network::NetNamespace::ingress().unwrap(),
        installation,
        node,
    });
    let ends = ["move-mesh-a", "move-mesh-b"];
    ip(&[
        "link", "add", ends[0], "type", "veth", "peer", "name", ends[1],
    ]);
    for (index, mesh) in meshes.iter().enumerate() {
        let namespace = mesh.namespace.descriptor().unwrap();
        let path = format!("/proc/{}/fd/{}", std::process::id(), namespace.as_raw_fd());
        ip(&["link", "set", ends[index], "netns", &path]);
        let own = format!("{}/128", mesh.address(nodes[index]).ip());
        let peer = format!("{}/128", mesh.address(nodes[1 - index]).ip());
        let mtu = canaveral_mesh::MESH_MTU.to_string();
        mesh.enter(move || {
            ip(&["link", "set", ends[index], "name", LINK]);
            ip(&["link", "set", LINK, "mtu", &mtu, "up"]);
            ip(&["-6", "addr", "add", &own, "dev", LINK, "nodad"]);
            ip(&["-6", "route", "add", &peer, "dev", LINK]);
            Ok(())
        })
        .unwrap();
    }
    meshes.map(|mesh| Arc::new(mesh) as Arc<dyn MoveNetwork>)
}
