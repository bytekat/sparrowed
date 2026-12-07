"""Tiny test DNS server (stdlib only) for the split-DNS check: answers A
queries for names under sparrowed-test.internal with 10.99.0.7, NXDOMAIN
otherwise. Listens on 127.0.0.1:15353 (UDP)."""
import socket
import struct

import sys
ZONE = sys.argv[1].encode()
PORT = int(sys.argv[2])
ADDR = bytes([10, 99, 0, 7])


def qname(msg, off):
    labels = []
    while msg[off]:
        n = msg[off]
        labels.append(msg[off + 1 : off + 1 + n])
        off += n + 1
    return b".".join(labels), off + 1


s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind(("127.0.0.1", PORT))
print(f"listening on 127.0.0.1:{PORT} for {ZONE.decode()}", flush=True)
while True:
    msg, peer = s.recvfrom(512)
    if len(msg) < 12:
        continue
    tid = msg[:2]
    name, end = qname(msg, 12)
    qtype, qclass = struct.unpack(">HH", msg[end : end + 4])
    question = msg[12 : end + 4]
    ours = name.lower() == ZONE or name.lower().endswith(b"." + ZONE)
    print(f"query {name.decode(errors='replace')} type {qtype} from {peer[0]}", flush=True)
    if ours and qtype == 1:
        answer = b"\xc0\x0c" + struct.pack(">HHIH", 1, 1, 60, 4) + ADDR
        reply = tid + struct.pack(">HHHHH", 0x8180, 1, 1, 0, 0) + question + answer
    elif ours:  # name exists, no record of this type
        reply = tid + struct.pack(">HHHHH", 0x8180, 1, 0, 0, 0) + question
    else:
        reply = tid + struct.pack(">HHHHH", 0x8183, 1, 0, 0, 0) + question
    s.sendto(reply, peer)
