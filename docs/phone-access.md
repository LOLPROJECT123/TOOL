# Phone access

**Phone access isn't usable yet.** TOOL does not listen for a phone, and there is nothing to turn
on. It still answers only this computer.

What exists so far is a list of this computer's network interfaces with what TOOL would accept:
`GET /api/phone-access/networks`, for the owner, on this computer. It only reads. It opens
nothing, stores nothing and contacts nothing.

An interface is accepted only when all of these are true:

- it is a tunnel, as far as the system says, such as a private network you set up yourself;
- no route through it reaches a public address, so neither the default route nor a part of it
  goes through it;
- it has a private address (`10/8`, `172.16/12`, `192.168/16`, `100.64/10` or `fc00::/7`).

Wi-Fi and Ethernet are refused. So is anything TOOL can't tell. The list is read on Windows,
Linux and macOS; other systems answer that TOOL can't tell. On macOS only a `utun` tunnel is
recognised, so Wi-Fi and Ethernet show there as an unknown kind. A Mac has `utun` tunnels of its
own, and they can appear in the list and can be accepted too.
