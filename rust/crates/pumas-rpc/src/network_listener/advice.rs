//! What a person is told about the firewall and about connecting clients.
//! Pumas changes no firewall and no router (ADR 0020 section 5).

use super::addresses::Reach;
use super::settings::{Encryption, Listen, DOCKER_HOST_NAME};
use crate::contract::{NetworkExample, NetworkFirewallAdvice};
use std::net::SocketAddr;

const PEM_FILE: &str = "pumas.pem";

pub(super) fn firewall(listen: &Listen, reach: Reach) -> Option<NetworkFirewallAdvice> {
    if reach == Reach::ThisComputer {
        return None;
    }
    let port = listen.port;
    let (note, check) = if cfg!(target_os = "macos") {
        (
            "macOS may ask whether pumas-rpc may accept incoming connections. Without your permission, other devices cannot connect.".to_owned(),
            "System Settings > Network > Firewall > Options lists what may accept connections.".to_owned(),
        )
    } else if cfg!(windows) {
        (
            "Windows may ask whether pumas-rpc may communicate on your networks. Allow private networks only, unless you know you need public ones.".to_owned(),
            "Windows Security > Firewall & network protection > Allow an app through firewall lists what is allowed.".to_owned(),
        )
    } else {
        let whom = if reach == Reach::Containers {
            "It can also block containers on this computer."
        } else {
            "Linux does not ask."
        };
        (
            format!("A firewall on this computer, such as ufw or firewalld, may block port {port}. {whom}"),
            format!("`sudo ufw status` or `sudo firewall-cmd --list-all` shows whether TCP port {port} is open."),
        )
    };
    let router = if reach == Reach::LocalNetwork {
        " Your router does not pass connections from the internet on to this computer unless you set it to."
    } else {
        ""
    };
    Some(NetworkFirewallAdvice {
        note: format!("Pumas does not change your firewall. {note}{router}"),
        check,
    })
}

/// The address a container uses, and what `docker run` needs for it.
fn from_container(listen: &Listen) -> (String, &'static str) {
    if !listen.address.is_loopback() {
        return (listen.address_and_port(), "");
    }
    if cfg!(target_os = "linux") {
        // Docker on Linux reaches this computer's own loopback only so.
        return (listen.address_and_port(), " --network host");
    }
    (format!("{DOCKER_HOST_NAME}:{}", listen.port), "")
}

pub(super) fn examples(listen: &Listen) -> Vec<NetworkExample> {
    let tls = listen.encryption == Encryption::Tls;
    let scheme = if tls { "https" } else { "http" };
    let trust = if tls {
        format!(" --cacert {PEM_FILE}")
    } else {
        String::new()
    };
    let (container, network) = from_container(listen);
    // Python and Node programs take the certificate to trust from these.
    let container_trust = if tls {
        format!(" \\\n  -v ./{PEM_FILE}:/{PEM_FILE}:ro -e SSL_CERT_FILE=/{PEM_FILE} -e NODE_EXTRA_CA_CERTS=/{PEM_FILE}")
    } else {
        String::new()
    };
    let save = if tls {
        format!(" (save the certificate as {PEM_FILE} first)")
    } else {
        String::new()
    };
    vec![
        NetworkExample {
            title: format!("List the models with curl{save}"),
            command: format!(
                "curl{trust} -H \"Authorization: Bearer $PUMAS_ENDPOINT_KEY\" {}/models",
                listen.base_url()
            ),
        },
        NetworkExample {
            title: format!("Start a Docker container that uses the models{save}"),
            command: format!(
                "docker run --rm{network} \\\n  -e OPENAI_BASE_URL={scheme}://{container}/v1 \\\n  -e OPENAI_API_KEY=\"$PUMAS_ENDPOINT_KEY\"{container_trust} \\\n  your-image"
            ),
        },
    ]
}

impl Listen {
    fn address_and_port(&self) -> String {
        SocketAddr::new(self.address, self.port).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listen(address: &str, encryption: Encryption) -> Listen {
        Listen {
            interface: "eth0".into(),
            address: address.parse().unwrap(),
            port: 9400,
            encryption,
            host_names: Vec::new(),
        }
    }

    #[test]
    fn examples_use_the_address_and_trust_the_certificate_only_with_tls() {
        let [curl, docker] =
            <[_; 2]>::try_from(examples(&listen("192.168.1.2", Encryption::Tls))).unwrap();
        assert!(curl.command.contains("--cacert pumas.pem"));
        assert!(curl.command.ends_with("https://192.168.1.2:9400/v1/models"));
        assert!(docker
            .command
            .contains("OPENAI_BASE_URL=https://192.168.1.2:9400/v1 "));
        assert!(docker.command.contains("SSL_CERT_FILE=/pumas.pem"));
        let [curl, docker] =
            <[_; 2]>::try_from(examples(&listen("172.17.0.1", Encryption::None))).unwrap();
        assert!(!curl.command.contains("--cacert"));
        assert!(docker.command.contains("=http://172.17.0.1:9400/v1 "));
        assert!(!docker.command.contains("pumas.pem"));
        let docker = &examples(&listen("127.0.0.1", Encryption::None))[1].command;
        assert_eq!(
            docker.contains("--network host"),
            cfg!(target_os = "linux"),
            "{docker}"
        );
        assert_eq!(
            docker.contains(DOCKER_HOST_NAME),
            !cfg!(target_os = "linux"),
            "{docker}"
        );
    }

    #[test]
    fn firewalls_matter_only_beyond_this_computer() {
        let listen = listen("192.168.1.2", Encryption::Tls);
        assert!(firewall(&listen, Reach::ThisComputer).is_none());
        for reach in [Reach::Containers, Reach::LocalNetwork, Reach::Vpn] {
            let advice = firewall(&listen, reach).unwrap();
            assert!(advice.note.contains("does not change your firewall"));
            assert!(!advice.check.is_empty());
        }
    }
}
