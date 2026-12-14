"""Golden data for crates/core/src/update_sig.rs: update_sig.py on valid and tampered signatures.

Every key here is a THROWAWAY key made from a seed written in the open (bytes(range(32)) and friends) with a test-only
RFC 8032 signer built on update_sig's own curve arithmetic (the same signer tests/test_updater.py uses). The real
release keys are never read; nothing touches the network, a file or a process.
"""
from __future__ import annotations

import base64
import hashlib

NAME = "update_sig"

L = 2 ** 252 + 27742317777372353535851937790883648493

# RFC 8032 section 7.1 (public key, message, signature): the first three short vectors and SHA(abc)
RFC = [
    ("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a", "",
     "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0"
     "595bbe24655141438e7a100b"),
    ("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c", "72",
     "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eae"
     "b4302aeeb00d291612bb0c00"),
    ("fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025", "af82",
     "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9"
     "716ed28dc027beceea1ec40a"),
    ("ec172b93ad5e563bf4932c70e1245034c35467ef2efd4d64ebf819683467e2bf",
     "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423"
     "643ce80e2a9ac94fa54ca49f",
     "dc2a4459e7369633a52b1bf277839a00201009a3efbf3ecb69bea2186c26b58909351fc9ac90b3ecfdfbc7c66431e0303dca179c"
     "138ac17ad9bef1177331a704"),
]

# the throwaway ssh-keygen fixture of tests/test_update_sig.py (its private half was deleted after signing)
FX_INPUTS = dict(repo="example-owner/example-repo", version="2.5.1", asset_name="AgentStart-Setup-2.5.1.exe",
                 size=123456, sha256="3f" * 16 + "a5" * 16)
FX_PUB_LINE = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJjUbA9TPCfk8ZiU/vbsd5Lr8zzfwAUoiI10wj1YKQHm throwaway-fixture"
FX_SIG512 = """-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgmNRsD1M8J+TxmJT+9ux3kuvzPN
/ABSiIjXTCPVgpAeYAAAATYWdlbnQtc3RhcnQtcmVsZWFzZQAAAAAAAAAGc2hhNTEyAAAA
UwAAAAtzc2gtZWQyNTUxOQAAAEAcGVOGzcsI1LM/IJ9D7Pu+48SoEpqza7fnF0kFPJ6u1S
SktbGFWEDP4Nl2YHBkhRxeIfGAvaIJTyz3GwOe700C
-----END SSH SIGNATURE-----
"""
FX_SIG256 = """-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgmNRsD1M8J+TxmJT+9ux3kuvzPN
/ABSiIjXTCPVgpAeYAAAATYWdlbnQtc3RhcnQtcmVsZWFzZQAAAAAAAAAGc2hhMjU2AAAA
UwAAAAtzc2gtZWQyNTUxOQAAAEADPBSgd54Pq9Ua58gqju76qex5FBt6ccOhNarXp33ps+
D6lBFBLTCoxAIC3SmFD/hlmSjzKlMDex/dLMpaDhEG
-----END SSH SIGNATURE-----
"""
FX_SIG_NS_GIT = """-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgmNRsD1M8J+TxmJT+9ux3kuvzPN
/ABSiIjXTCPVgpAeYAAAADZ2l0AAAAAAAAAAZzaGE1MTIAAABTAAAAC3NzaC1lZDI1NTE5
AAAAQMwNBOFeBZvC2OKYbUPCxwKPX5t9SzdZ/bXWCeFl0hTr2Y7hkS9p8F/ROWUP8KmhIS
qpJhN1l2oEa/HU9IsH2QQ=
-----END SSH SIGNATURE-----
"""
FX_SIG_ECDSA = """-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAAGgAAAATZWNkc2Etc2hhMi1uaXN0cDI1NgAAAAhuaXN0cDI1NgAAAE
EEX5c5c6EFP2SpuwD2rRbozlSKGXQthzcrpRgsLPQyOzLSTGxPMcQ8dUbijBjcrm6i1X2l
5W36bCzvSlmvzXEK1QAAABNhZ2VudC1zdGFydC1yZWxlYXNlAAAAAAAAAAZzaGE1MTIAAA
BkAAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAABJAAAAIQCxfzLe0N1zMjWsfmXoKQblMryh
YD/s563CsofOXSC+owAAACAlzHgoXEG6ts20JfNX4fpeBteEzYg3NE9SeqLwsFXPhA==
-----END SSH SIGNATURE-----
"""

SEEDS = {"a": bytes(range(32)), "b": bytes(range(100, 132)), "c": bytes(range(50, 82))}


def _compress(S, p) -> bytes:
    x, y, z, _t = p
    zi = pow(z, -1, S._P)
    x, y = x * zi % S._P, y * zi % S._P
    return (y | ((x & 1) << 255)).to_bytes(32, "little")


def _key(S, seed: bytes):
    h = hashlib.sha512(seed).digest()
    a = (int.from_bytes(h[:32], "little") & ((1 << 254) - 8)) | (1 << 254)
    return a, h[32:], _compress(S, S._mul(a, S._G))


def _sign(S, seed: bytes, msg: bytes) -> bytes:
    a, prefix, pub = _key(S, seed)
    r = int.from_bytes(hashlib.sha512(prefix + msg).digest(), "little") % S._L
    big_r = _compress(S, S._mul(r, S._G))
    k = int.from_bytes(hashlib.sha512(big_r + pub + msg).digest(), "little") % S._L
    return big_r + ((r + k * a) % S._L).to_bytes(32, "little")


def _s(b: bytes) -> bytes:
    return len(b).to_bytes(4, "big") + b


def _blob(*, key, sig, magic=b"SSHSIG", version=1, key_type=b"ssh-ed25519", key_extra=b"",
          ns=b"agent-start-release", reserved=b"", hash_alg=b"sha512", sig_type=b"ssh-ed25519", sig_extra=b"",
          trailing=b"") -> bytes:
    pk = _s(key_type) + _s(key) + key_extra
    sg = _s(sig_type) + _s(sig) + sig_extra
    return magic + version.to_bytes(4, "big") + _s(pk) + _s(ns) + _s(reserved) + _s(hash_alg) + _s(sg) + trailing


def _armor(blob: bytes, width: int = 70) -> str:
    t = base64.b64encode(blob).decode()
    return ("-----BEGIN SSH SIGNATURE-----\n" + "\n".join(t[i:i + width] for i in range(0, len(t), width))
            + "\n-----END SSH SIGNATURE-----\n")


def _sshsig(S, seed: bytes, message: bytes, ns: str = "agent-start-release", alg: str = "sha512") -> str:
    pub = _key(S, seed)[2]
    sig = _sign(S, seed, S.signed_blob(ns, alg, message))
    return _armor(_blob(key=pub, sig=sig, ns=ns.encode(), hash_alg=alg.encode()))


def _flip(text: str, line: int, col: int) -> str:
    lines = text.splitlines()
    c = lines[line][col]
    lines[line] = lines[line][:col] + ("A" if c != "A" else "B") + lines[line][col + 1:]
    return "\n".join(lines) + "\n"


def generate():
    import update_sig as S

    pubs = {k: _key(S, v)[2] for k, v in SEEDS.items()}
    data = {"keys": [{"seed": v.hex(), "pub": pubs[k].hex(), "sig_of_abc": _sign(S, v, b"abc").hex()}
                     for k, v in SEEDS.items()],
            "verify": [], "manifest": [], "parse": [], "signed_blob": [], "pubkey": [], "enabled": [],
            "release": []}

    # ---- verify_ed25519
    def ver(pk: bytes, msg: bytes, sig: bytes, label: str) -> None:
        data["verify"].append({"label": label, "pk": pk.hex(), "msg": msg.hex(), "sig": sig.hex(),
                               "out": S.verify_ed25519(pk, msg, sig)})

    vecs = [(bytes.fromhex(p), bytes.fromhex(m), bytes.fromhex(s)) for p, m, s in RFC]
    for k, v in SEEDS.items():
        for msg in (b"", b"abc", b"x" * 300):
            vecs.append((pubs[k], msg, _sign(S, v, msg)))
    for i, (pk, msg, sig) in enumerate(vecs):
        ver(pk, msg, sig, f"vector {i}")
        ver(pk, msg + b"x", sig, f"vector {i}: tampered message")
        for pos in (0, 5, 31, 32, 40, 63):
            bad = bytearray(sig)
            bad[pos] ^= 1
            ver(pk, msg, bytes(bad), f"vector {i}: byte {pos} flipped")
        other = vecs[0][0] if pk != vecs[0][0] else vecs[1][0]
        ver(other, msg, sig, f"vector {i}: wrong key")
        s_int = int.from_bytes(sig[32:], "little")
        if s_int + L < 2 ** 256:
            ver(pk, msg, sig[:32] + (s_int + L).to_bytes(32, "little"), f"vector {i}: S + L")
    pk, msg, sig = vecs[1]
    ver(pk, msg, sig[:32] + L.to_bytes(32, "little"), "S == L")
    ver(pk, msg, sig[:32] + (L - 1).to_bytes(32, "little"), "S == L - 1 (canonical, wrong)")
    ver(pk, msg, sig[:32] + b"\xff" * 32, "S = 2^256 - 1")
    ver(pk[:31], msg, sig, "key 31 bytes")
    ver(pk + b"\x00", msg, sig, "key 33 bytes")
    ver(pk, msg, sig[:63], "signature 63 bytes")
    ver(pk, msg, sig + b"\x00", "signature 65 bytes")
    ver(b"", b"", b"", "empty")
    ver(pk, msg, b"\x00" * 64, "all-zero signature")
    ver(pk, msg, hashlib.sha512(b"junk").digest(), "junk signature")
    ver(b"\xff" * 32, msg, sig, "key y >= p")
    ver(pk, msg, b"\xff" * 32 + sig[32:], "R y >= p")
    ver(bytes.fromhex("02" + "00" * 31), msg, sig, "key y = 2 (not on the curve)")
    ver(bytes.fromhex("01" + "00" * 30 + "80"), msg, sig, "key x = 0 with the sign bit set")
    # y = p + 1 (non-canonical spelling of y = 1)
    ver((2 ** 255 - 19 + 1).to_bytes(32, "little"), msg, sig, "key y = p + 1 (non-canonical)")

    # ---- manifest
    good = dict(repo="a/b", version="1.2", asset_name="AgentStart-Setup-1.2.exe", size=5, sha256="0" * 64)
    cases = [dict(repo="owner-1/agent-start", version="1.4.0", asset_name="AgentStart-Setup-1.4.0.exe",
                  size=12345678, sha256="ab" * 32), dict(FX_INPUTS), dict(good),
             {**good, "version": "1.2.3.4", "asset_name": "AgentStart-Setup-1.2.3.4.exe"},
             {**good, "version": "0", "asset_name": "AgentStart-Setup-0.exe"},
             {**good, "version": "999999.0", "asset_name": "AgentStart-Setup-999999.0.exe"},
             {**good, "repo": "a" * 39 + "/b"}, {**good, "repo": "a/" + "b" * 100}, {**good, "repo": "A-1/x.y_z-"},
             {**good, "size": 2 ** 62}]
    for r in ("", "ab", "a/b/c", "/b", "a/", "-a/b", "a b/c", "a/b c", "a/..", "a/.", "ä/b", "a\\b", "a/b\n",
              "a/b\r", "a/b\x00", "x" * 40 + "/b", "a/" + "b" * 101, "a/...", "a/.b"):
        cases.append({**good, "repo": r})
    for v in ("", "1.2.3.4.5", "01.2", "1.02", "1234567", "v1.2", "1..2", ".1", "1.", "1.2 ", " 1.2", "1.2\n",
              "١.2", "1,2", "-1", "1.0000000"):
        cases.append({**good, "version": v, "asset_name": f"AgentStart-Setup-{v}.exe"})
    for a in ("AgentStart-Setup-1.3.exe", "agentstart-setup-1.2.exe", "AgentStart-Setup-1.2.exe.sig",
              "AgentStart-Setup-1.2.EXE", "dist/AgentStart-Setup-1.2.exe", "AgentStart-Setup-1.2.0.exe",
              "AgentStart-Setup-1.2.exe\n", "AgentStart-Setup-1.2.exe\x00", ""):
        cases.append({**good, "asset_name": a})
    for z in (0, -1, -(2 ** 63)):
        cases.append({**good, "size": z})
    for h in ("AB" * 32, "0" * 63, "0" * 65, "g" * 64, "0" * 63 + "\n", " " + "0" * 64, ""):
        cases.append({**good, "sha256": h})
    for c in cases:
        try:
            out = S.manifest(c["repo"], c["version"], c["asset_name"], c["size"], c["sha256"]).hex()
        except S.SigError:
            out = None
        data["manifest"].append({**c, "out": out})

    # ---- parse_sshsig (text in, parsed fields or null out)
    fx = S.parse_sshsig(FX_SIG512)
    fx_pub = S.public_key_from_openssh(FX_PUB_LINE)
    sig64 = fx.signature

    def blob(**kw) -> bytes:
        return _blob(key=kw.pop("key", fx_pub), sig=kw.pop("sig", sig64), **kw)

    texts = {
        "fixture sha512": FX_SIG512, "fixture sha256": FX_SIG256, "fixture namespace git": FX_SIG_NS_GIT,
        "real ecdsa signature": FX_SIG_ECDSA,
        "CRLF": FX_SIG512.replace("\n", "\r\n"), "no final newline": FX_SIG512.rstrip("\n"),
        "surrounding spaces": "  \t" + FX_SIG512 + " \x0b\x0c\x1c ",
        "one long base64 line": _armor(blob(), 10_000), "short lines": _armor(blob(), 4),
        "bad magic": _armor(blob(magic=b"SSHSIH")), "version 2": _armor(blob(version=2)),
        "version 0": _armor(blob(version=0)), "reserved field not empty": _armor(blob(reserved=b"x")),
        "trailing bytes": _armor(blob(trailing=b"\x00")), "key type ssh-rsa": _armor(blob(key_type=b"ssh-rsa")),
        "key 31 bytes": _armor(blob(key=fx_pub[:31])), "key 33 bytes": _armor(blob(key=fx_pub + b"\x00")),
        "extra bytes in the key blob": _armor(blob(key_extra=b"\x00")),
        "signature type rsa-sha2-512": _armor(blob(sig_type=b"rsa-sha2-512")),
        "signature 63 bytes": _armor(blob(sig=sig64[:63])),
        "extra bytes in the signature blob": _armor(blob(sig_extra=b"\x00\x00\x00\x00")),
        "truncated blob": _armor(blob()[:-5]),
        "huge length field": _armor(b"SSHSIG" + (1).to_bytes(4, "big") + b"\xff\xff\xff\xf0" + b"\x00" * 40),
        "length one past the end": _armor(b"SSHSIG" + (1).to_bytes(4, "big") + (5).to_bytes(4, "big") + b"abcd"),
        "only the magic": _armor(b"SSHSIG"), "magic and 3 bytes": _armor(b"SSHSIG\x00\x00\x00"),
        "empty body": "-----BEGIN SSH SIGNATURE-----\n-----END SSH SIGNATURE-----\n",
        "missing BEGIN": FX_SIG512.replace("-----BEGIN SSH SIGNATURE-----\n", ""),
        "missing END": FX_SIG512.replace("-----END SSH SIGNATURE-----\n", ""),
        "wrong armor label": FX_SIG512.replace("SSH SIGNATURE", "PGP SIGNATURE"),
        "text before the armor": "hello\n" + FX_SIG512, "trailing garbage after END": FX_SIG512 + "garbage\n",
        "blank line inside": FX_SIG512.replace("PN\n/AB", "PN\n\n/AB"),
        "non-base64 character": FX_SIG512.replace("U1NIU0lH", "U1NIU0l*"),
        "space inside a base64 line": FX_SIG512.replace("U1NIU0lH", "U1NI U0lH"),
        "tab inside a base64 line": FX_SIG512.replace("U1NIU0lH", "U1NI\tU0lH"),
        "broken base64 padding": FX_SIG512.replace("700C\n", "700C=\n"),
        "padding in the middle": FX_SIG512.replace("PN\n/AB", "PN==\n/AB"),
        "non-canonical last base64 char": FX_SIG_NS_GIT.replace("2QQ=", "2QR="),
        "lone CR line end": FX_SIG512.replace("\n", "\r"),
        "non-ASCII": FX_SIG512.replace("U1NIU0lH", "U1NIU0lé"),
        "oversized": FX_SIG512 + " " * S.MAX_SIG_BYTES, "exactly MAX_SIG_BYTES": FX_SIG512 + " " * (
            S.MAX_SIG_BYTES - len(FX_SIG512)),
        "empty": "", "non-ASCII namespace": _armor(blob(ns="nä".encode())),
        "empty namespace": _armor(blob(ns=b"")), "hash sha1": _armor(blob(hash_alg=b"sha1")),
        "namespace with NUL": _armor(blob(ns=b"agent-start-release\x00")),
    }
    for label, text in texts.items():
        try:
            p = S.parse_sshsig(text)
            out = {"key": p.public_key.hex(), "ns": p.namespace, "alg": p.hash_alg, "sig": p.signature.hex()}
        except S.SigError:
            out = None
        data["parse"].append({"label": label, "text": text, "out": out})
    raw_bytes = [b"\xff\xfe" + FX_SIG512.encode(), FX_SIG512.encode() + b" " * 5000]
    for b in raw_bytes:
        try:
            S.parse_sshsig(b)
            out = True
        except S.SigError:
            out = None
        data["parse"].append({"label": "bytes", "hex": b.hex(), "out": out})

    # ---- signed_blob
    for ns, alg, msg in (("agent-start-release", "sha512", S.manifest(**FX_INPUTS)), ("x", "sha256", b""),
                         ("agent-start-release", "md5", b"m"), ("", "sha512", b"m"), ("nä", "sha512", b"m"),
                         ("file", "sha512", b"\x00" * 1000), ("a", "SHA512", b"")):
        try:
            out = S.signed_blob(ns, alg, msg).hex()
        except S.SigError:
            out = None
        data["signed_blob"].append({"ns": ns, "alg": alg, "msg": msg.hex(), "out": out})

    # ---- public_key_from_openssh
    b64 = FX_PUB_LINE.split()[1]
    raw = base64.b64decode(b64)
    lines = [FX_PUB_LINE, f"ssh-ed25519 {b64}", f"  ssh-ed25519 {b64} a b c \n", f"ssh-ed25519\t{b64}\tc",
             f"ssh-rsa {b64}", "ssh-ed25519 AAAA*AAA",
             "ssh-ed25519 " + base64.b64encode(raw[:-1]).decode(),
             "ssh-ed25519 " + base64.b64encode(raw + b"\x00").decode(),
             "ssh-ed25519 " + base64.b64encode(_s(b"ssh-rsa") + _s(fx_pub)).decode(),
             "ssh-ed25519 " + base64.b64encode(_s(b"ssh-ed25519") + _s(b"\xff" * 32)).decode(),
             f"{FX_PUB_LINE}\n{FX_PUB_LINE}", f"restrict {FX_PUB_LINE}", "", "ssh-ed25519",
             f"ssh-ed25519 {b64}\x00", "ssh-ed25519 " + b64[:-1], f"ssh-ed25519 {b64}=",
             "x" * 5000, f"ssh-ed25519 {b64} ä"]
    for ln in lines:
        try:
            out = S.public_key_from_openssh(ln).hex()
        except S.SigError:
            out = None
        data["pubkey"].append({"line": ln, "out": out})

    # ---- enabled
    for keys in ([], [fx_pub], [fx_pub[:31]], [b"\xff" * 32], [b"\xff" * 32, pubs["a"]],
                 [bytes.fromhex("01" + "00" * 31)], list(S.PUBLIC_KEYS)):
        data["enabled"].append({"keys": [k.hex() for k in keys], "out": S.enabled(tuple(keys))})
    data["shipped_keys"] = [k.hex() for k in S.PUBLIC_KEYS]

    # ---- verify_release
    sha = hashlib.sha256(b"installer").hexdigest()
    rel = dict(repo="warrenjbg/agent-start", version="9.9.0", asset_name="AgentStart-Setup-9.9.0.exe",
               size=60000, sha256=sha)

    def signed(seed="a", ns="agent-start-release", alg="sha512", **over) -> str:
        return _sshsig(S, SEEDS[seed], S.manifest(**{**rel, **over}), ns, alg)

    def vr(label, text, keys, fields=None) -> None:
        f = {**rel, **(fields or {})}
        data["release"].append({"label": label, "text": text, "keys": [k.hex() for k in keys], **f,
                                "out": S.verify_release(text, keys=tuple(keys), **f)})

    good = signed()
    trust = [pubs["c"], pubs["a"]]
    vr("good sha512", good, trust)
    vr("good sha256", signed(alg="sha256"), trust)
    vr("good, only key", good, [pubs["a"]])
    vr("CRLF copy", good.replace("\n", "\r\n"), trust)
    vr("invalid entries in the trusted set ignored", good, [b"\x00" * 31, b"\xff" * 32, pubs["a"]])
    vr("empty trusted set", good, [])
    vr("only invalid trusted entries", good, [b"\x00" * 31])
    vr("signed by a stranger", signed(seed="b"), trust)
    vr("key not trusted", good, [pubs["c"]])
    vr("namespace file", signed(ns="file"), trust)
    vr("namespace git", signed(ns="git"), trust)
    vr("replay as 9.9.1", good, trust, {"version": "9.9.1", "asset_name": "AgentStart-Setup-9.9.1.exe"})
    vr("downgrade to 9.8.0", good, trust, {"version": "9.8.0", "asset_name": "AgentStart-Setup-9.8.0.exe"})
    vr("same version spelled 9.9.0.0", good, trust, {"version": "9.9.0.0",
                                                    "asset_name": "AgentStart-Setup-9.9.0.0.exe"})
    vr("another size", good, trust, {"size": 60001})
    vr("another sha256", good, trust, {"sha256": "cd" * 32})
    vr("another repo", good, trust, {"repo": "someone/else"})
    vr("unsignable fields", good, trust, {"version": "v9.9.0"})
    vr("unsignable size", good, trust, {"size": 0})
    for line in (1, 2, 3, 4):
        for col in (0, 10, 40, 69):
            if line < len(good.splitlines()) - 1 and col < len(good.splitlines()[line]):
                vr(f"tampered line {line} col {col}", _flip(good, line, col), trust)
    key_a = pubs["a"]
    real_sig = S.parse_sshsig(good).signature
    vr("embedded key swapped for another trusted key",
       _armor(_blob(key=pubs["c"], sig=real_sig)), trust)
    vr("trailing bytes inside the blob", _armor(_blob(key=key_a, sig=real_sig, trailing=b"\x00")), trust)
    vr("hash sha1", _armor(_blob(key=key_a, sig=real_sig, hash_alg=b"sha1")), trust)
    vr("hash sha256 label on a sha512 signature", _armor(_blob(key=key_a, sig=real_sig, hash_alg=b"sha256")), trust)
    vr("S + L", _armor(_blob(key=key_a, sig=real_sig[:32] + (int.from_bytes(real_sig[32:], "little") + L)
                             .to_bytes(32, "little"))), trust)
    vr("oversized", good + "\n" * S.MAX_SIG_BYTES, trust)
    vr("trailing garbage", good + "x", trust)
    vr("empty", "", trust)
    vr("junk", "hello", trust)
    vr("fixture sha512, fixture key", FX_SIG512, [fx_pub], FX_INPUTS)
    vr("fixture sha256, fixture key", FX_SIG256, [fx_pub], FX_INPUTS)
    vr("fixture, shipped keys", FX_SIG512, list(S.PUBLIC_KEYS), FX_INPUTS)
    vr("fixture namespace git", FX_SIG_NS_GIT, [fx_pub], FX_INPUTS)
    vr("fixture ecdsa", FX_SIG_ECDSA, [fx_pub], FX_INPUTS)
    vr("fixture for 2.5.0", FX_SIG512, [fx_pub], {**FX_INPUTS, "version": "2.5.0",
                                                  "asset_name": "AgentStart-Setup-2.5.0.exe"})
    return data
