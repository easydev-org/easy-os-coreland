# netstack_rs

Userspace TCP/IP stack service: drives the virtio-net device (as a capability)
and runs smoltcp over it. Kernel has zero net code.

Demo: ICMP echo (ping, answered by smoltcp automatically) + a UDP echo server on
port 7. A Python socket-netdev peer on the host verifies both deterministically.
