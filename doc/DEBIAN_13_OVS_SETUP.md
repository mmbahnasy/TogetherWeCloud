# Open vSwitch setup on Debian 13

Run these steps on **each configured server**:

```bash
sudo apt update
sudo apt install -y openvswitch-switch openvswitch-common iproute2 util-linux
sudo systemctl enable --now openvswitch-switch
```

Confirm the service and tools are available:

```bash
systemctl is-active openvswitch-switch
command -v ovs-vsctl
command -v ip
command -v nsenter
sudo ovs-vsctl show
```

`openvswitch-switch` provides the switch service, and `openvswitch-common`
provides its command-line tools.

If `br0` does not already exist, create an **empty** bridge:

```bash
sudo ovs-vsctl --may-exist add-br br0
sudo ovs-vsctl br-exists br0
sudo ovs-vsctl list-ports br0
```

An empty bridge will not connect containers to other servers or the outside
network. For that, connect the OVS uplink to the correct network interface and
ensure the upstream network allows the service VLANs. **Do not attach an
interface to `br0` until you have confirmed which interface is the uplink and
planned how to preserve the server's management IP and route.** A mistaken
change can disconnect SSH. Use console or out-of-band access for that work.

The available VLAN range is **100–4094**; VLAN 4095 is reserved. The uplinks
and trunks must permit these VLANs on every server. The API's SSH account must
be able to run Docker directly and run `ovs-vsctl`, `ip`, and `nsenter` using
non-interactive `sudo -n`.

The API starts containers with Docker networking disabled, adds a tagged OVS
port to `br0`, and assigns a static IP from a per-VLAN `/20` subnet in
`10.0.0.0/8`. The OVS port receives its VLAN tag before it is brought up. No
gateway is configured; this setup provides same-user container connectivity
only, not access to other networks or the internet.

References:

- [Debian Trixie package file list for Open vSwitch](https://packages.debian.org/trixie/amd64/openvswitch-switch/filelist)
- [Open vSwitch Debian installation guidance](https://docs.openvswitch.org/en/latest/intro/install/debian/)
- [Open vSwitch VLAN FAQ](https://docs.openvswitch.org/en/latest/faq/vlan/)
