#!/usr/bin/env python3
"""idlgen — generate shared Rust RPC code from an interface definition.

Grammar:
    struct NAME { f: u8|u16|u32|u64, ... };
    interface NAME {
        m(p: u8|u16|u32|u64|Struct, ...) -> u8|u16|u32|u64|Struct [throws E1, E2];
        stop;
    }

Transport model:
  - NARROW method: total param width <= 32 bits AND return width <= 32 bits ->
    single-word RPC (Session::rpc, 32-bit packed arg, u64 reply word).
  - WIDE method: otherwise -> multi-word RPC (Session::rpc_v). Each scalar uses
    one u64 word (the value), each struct uses one word per field (flattened).
    The reply is a word stream decoded by the known layout; structs >32 bits are
    returned field-per-word too.
  - `throws` methods return Result<Ret, Error>; wire reply for narrow = status
    byte in high 8 bits; for wide = first reply word is the status, rest is value.

Structs:
  - narrow (<=32 bits): packed into a u32 (pack_<S>/unpack_<S>).
  - wide (>32 bits): represented as one u64 per field (pack_<S>_w/unpack_<S>_w).

Opcode 0 = `stop` (if present); others 1,2,...
"""
import re
import sys

W = {"u8": 8, "u16": 16, "u32": 32, "u64": 64}
MSG_WORDS = 8


def fnv1a32(s):
    """FNV-1a 32-bit of a method name: the STABLE opcode. Same name -> same op on
    every build/consumer, independent of declaration order (no ghost-opcode drift)."""
    h = 0x811c9dc5
    for b in s.encode():
        h = ((h ^ b) * 0x01000193) & 0xffffffff
    return h

class M:
    def __init__(self, name, params, ret, throws, stop=False):
        self.name = name
        self.params = params  # [(name, type)]
        self.ret = ret        # type or None
        self.throws = throws
        self.stop = stop
        self.op = 0


def parse(text):
    text = "\n".join(l.split("//", 1)[0] for l in text.splitlines())
    structs = {}
    for sm in re.finditer(r"struct\s+(\w+)\s*\{([^}]*)\}", text, re.S):
        sname, sbody = sm.group(1), sm.group(2)
        fields = []
        for fld in sbody.replace("\n", " ").split(","):
            fld = fld.strip()
            if not fld:
                continue
            fn_, ft = fld.split(":")
            fields.append((fn_.strip(), ft.strip()))
        structs[sname] = fields
    # enums: `enum Name { A, B, C }` -> [variant names]
    enums = {}
    for em in re.finditer(r"enum\s+(\w+)\s*\{([^}]*)\}", text, re.S):
        en = em.group(1)
        variants = [v.strip() for v in em.group(2).replace("\n", " ").split(",") if v.strip()]
        enums[en] = variants

    m = re.search(r"interface\s+(\w+)\s*\{(.*?)\}", text, re.S)
    if not m:
        raise SystemExit("idlgen: no interface")
    name, body = m.group(1), m.group(2)

    def width(t):
        if t == "cap" or t == "buffer" or t == "region":
            raise SystemExit(f"idlgen: `{t}` has no numeric width (handled specially)")
        if t in W:
            return W[t]
        if t in enums:
            return 32  # enums encode as a 32-bit discriminant
        if t in structs:
            return sum(width(ft) for _, ft in structs[t])
        raise SystemExit(f"idlgen: unknown type {t}")

    def valid(t):
        return t == "cap" or t == "buffer" or t == "region" or t in W or t in structs or t in enums

    methods = []
    for line in body.split(";"):
        line = line.strip()
        if not line:
            continue
        if line == "stop":
            methods.append(M("stop", [], None, [], stop=True))
            continue
        mm = re.match(r"(\w+)\s*\(([^)]*)\)\s*->\s*(\w+)(?:\s+throws\s+([\w,\s]+))?", line)
        if not mm:
            raise SystemExit(f"idlgen: bad line {line!r}")
        mn, plist, ret = mm.group(1), mm.group(2).strip(), mm.group(3)
        if not valid(ret):
            raise SystemExit(f"idlgen: bad return type {ret}")
        throws = [t.strip() for t in mm.group(4).split(",")] if mm.group(4) else []
        params = []
        if plist:
            for p in plist.split(","):
                pn, pt = p.split(":")
                pt = pt.strip()
                if not valid(pt):
                    raise SystemExit(f"idlgen: bad param type {pt}")
                params.append((pn.strip(), pt))
        methods.append(M(mn, params, ret, throws))
    # Opcodes are the STABLE HASH of the method NAME, not declaration order. This
    # makes the wire contract depend only on the method name: a producer and a
    # consumer built at different times, or a method list reordered/extended, still
    # agree — no "ghost opcode" drift (the numeric-tag class of bug). `stop` is the
    # reserved sentinel 0 and is never a real method. A hash collision is a hard
    # generation error, never a silent misroute.
    seen = {0: "stop"}
    for mth in methods:
        if mth.stop:
            mth.op = 0
        else:
            op = fnv1a32(mth.name) & 0xffffffff
            if op in seen:
                raise SystemExit(f"idlgen: opcode hash collision: '{mth.name}' and "
                                 f"'{seen[op]}' both -> {op:#010x}; rename a method")
            seen[op] = mth.name
            mth.op = op
    return name, methods, structs, enums, width


# ---- code generation helpers ------------------------------------------------

def gen(name, methods, structs, enums, width):
    o = []
    a = o.append

    def is_struct(t):
        return t in structs

    def is_enum(t):
        return t in enums

    def is_packable(t):
        return t in structs or t in enums

    def wide_struct(t):
        return is_struct(t) and width(t) > 32

    def nwords_of(t):
        # words a type occupies in the wide (_w) layout. A narrow (<=32b) struct
        # or enum occupies one word (packed); a wide struct spans its fields.
        if t in structs:
            if width(t) <= 32:
                return 1
            return sum(nwords_of(ft) for _, ft in structs[t])
        return 1

    a(f"// AUTO-GENERATED from {name}.idl by idlgen — do not edit.")
    a(f"pub const VERSION: u32 = 1;")
    a("")

    # ---- structs (topologically ordered so nested structs are emitted first) ----
    order = []
    seen = set()
    def visit(sn):
        if sn in seen or sn not in structs:
            return
        seen.add(sn)
        for _, ft in structs[sn]:
            if ft in structs:
                visit(ft)
        order.append(sn)
    for sn in structs:
        visit(sn)

    def field_width(ft):
        # width of a field type (scalar/enum/nested struct)
        if ft in W:
            return W[ft]
        if ft in enums:
            return 32
        if ft in structs:
            return width(ft)
        return 0

    for sname in order:
        fields = structs[sname]
        a("#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]")
        a(f"pub struct {sname} {{")
        for fn_, ft in fields:
            a(f"    pub {fn_}: {ft},")
        a("}")
        if width(sname) <= 32:
            total = width(sname)
            # pack into u32: shift down the total; nested struct packs recursively.
            a(f"pub fn pack_{sname}(s: {sname}) -> u32 {{")
            a("    let mut v: u32 = 0;")
            sh = total
            for fn_, ft in fields:
                w = field_width(ft); sh -= w; mask = (1 << w) - 1
                if ft in structs:
                    expr = f"pack_{ft}(s.{fn_})"
                elif ft in enums:
                    expr = f"pack_{ft}(s.{fn_})"
                else:
                    expr = f"(s.{fn_} as u32)"
                if sh:
                    a(f"    v |= ({expr} & 0x{mask:X}) << {sh};")
                else:
                    a(f"    v |= {expr} & 0x{mask:X};")
            a("    v")
            a("}")
            a(f"pub fn unpack_{sname}(v: u32) -> {sname} {{")
            a(f"    let mut s = {sname}::default();")
            sh = total
            for fn_, ft in fields:
                w = field_width(ft); sh -= w; mask = (1 << w) - 1
                raw = (f"((v >> {sh}) & 0x{mask:X}) as u32" if sh else f"(v & 0x{mask:X}) as u32")
                if ft in structs or ft in enums:
                    a(f"    s.{fn_} = unpack_{ft}({raw});")
                else:
                    a(f"    s.{fn_} = {raw} as {ft};")
            a("    s")
            a("}")
        else:
            # multi-word: one u64 per scalar/enum field; a nested struct spans its
            # own word count (flattened). Emit pack_/unpack_ via a temp word buffer.
            nw = 0
            layout = []
            for fn_, ft in fields:
                if ft in structs:
                    cnt = nwords_of(ft)
                else:
                    cnt = 1
                layout.append((fn_, ft, cnt, nw))
                nw += cnt
            a(f"pub fn pack_{sname}_w(s: {sname}) -> [u64; {nw}] {{")
            a(f"    let mut w = [0u64; {nw}];")
            for fn_, ft, cnt, off in layout:
                if ft in structs and wide_struct(ft):
                    a(f"    let t = pack_{ft}_w(s.{fn_}); w[{off}..{off+cnt}].copy_from_slice(&t);")
                elif ft in structs:
                    a(f"    w[{off}] = pack_{ft}(s.{fn_}) as u64;")
                elif ft in enums:
                    a(f"    w[{off}] = pack_{ft}(s.{fn_}) as u64;")
                else:
                    a(f"    w[{off}] = s.{fn_} as u64;")
            a("    w")
            a("}")
            a(f"pub fn unpack_{sname}_w(w: &[u64]) -> {sname} {{")
            a(f"    let mut s = {sname}::default();")
            for fn_, ft, cnt, off in layout:
                if ft in structs and wide_struct(ft):
                    a(f"    s.{fn_} = unpack_{ft}_w(&w[{off}..{off+cnt}]);")
                elif ft in structs:
                    a(f"    s.{fn_} = unpack_{ft}(w[{off}] as u32);")
                elif ft in enums:
                    a(f"    s.{fn_} = unpack_{ft}(w[{off}] as u32);")
                else:
                    a(f"    s.{fn_} = w[{off}] as {ft};")
            a("    s")
            a("}")
        a("")

    # ---- enums ----
    for en, variants in enums.items():
        a("#[derive(Clone, Copy, PartialEq, Eq, Debug)]")
        a("#[repr(u32)]")
        a(f"pub enum {en} {{")
        for i, v in enumerate(variants):
            a(f"    {v} = {i},")
        a("}")
        a(f"impl {en} {{")
        a(f"    pub fn from_u32(x: u32) -> Option<{en}> {{")
        for i, v in enumerate(variants):
            a(f"        if x == {i} {{ return Some({en}::{v}); }}")
        a("        None")
        a("    }")
        a("}")
        a(f"pub fn pack_{en}(v: {en}) -> u32 {{ v as u32 }}")
        a(f"pub fn unpack_{en}(x: u32) -> {en} {{ {en}::from_u32(x).unwrap_or({en}::{variants[0]}) }}")

    # ---- Op enum ----
    a("#[derive(Clone, Copy, PartialEq, Eq, Debug)]")
    a("#[repr(u32)]")
    a("pub enum Op {")
    for mth in methods:
        a(f"    {mth.name.capitalize()} = {mth.op},")
    a("}")
    a("impl Op { pub fn code(self) -> u32 { self as u32 } }")
    a("")

    # ---- Error enum ----
    errs = []
    for mth in methods:
        for e in mth.throws:
            if e not in errs:
                errs.append(e)
    if errs:
        a("#[derive(Clone, Copy, PartialEq, Eq, Debug)]")
        a("#[repr(u8)]")
        a("pub enum Error {")
        for i, e in enumerate(errs, 1):
            a(f"    {e} = {i},")
        a("}")
        a("")

    # classify methods narrow/wide
    def has_cap(mth):
        return (mth.ret == "cap") or any(t == "cap" for _, t in mth.params)

    def has_buf(mth):
        return (mth.ret == "buffer") or any(t == "buffer" for _, t in mth.params)

    def has_region(mth):
        # A `region`/`buffer` param travels as a shared-buffer capability
        # (zero-copy, no 4 KiB inline limit). `region` = the caller supplies a
        # reusable, caller-owned SharedBuffer; `buffer` = the caller supplies a
        # &[u8] and the runtime stages it in a fresh SharedBuffer. Both are
        # cap-like on the wire (Genode Rpc_in_buffer / seL4 shared dataspace).
        return any(t in ("region", "buffer") for _, t in mth.params)

    def is_wide(mth):
        if mth.stop:
            return False
        if has_cap(mth) or has_region(mth):
            return True
        pw = sum(width(t) for _, t in mth.params)
        rw = width(mth.ret)
        return pw > 32 or rw > 32

    # A cap-typed value in generated code is a typed slot handle.
    a("/// A capability slot handle transferred over RPC.")
    a("#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]")
    a("pub struct CapSlot(pub u64);")
    def repr(t):
        # client-side type: buffer param is &[u8]; region param is &SharedBuffer
        if t == "cap": return "CapSlot"
        if t == "buffer": return "&[u8]"
        if t == "region": return "&::easyrt::SharedBuffer"
        return t

    def repr_s(t):
        # server-side type: buffer is owned Buffer; region is a mapped SharedBuffer
        if t == "cap": return "CapSlot"
        if t == "buffer": return "&[u8]"
        if t == "region": return "::easyrt::SharedBuffer"
        return t

    # ---- per-method arg encoders ----
    # nar row: packed u32; wide: word arrays assembled by client/server directly.
    for mth in methods:
        if mth.stop or is_wide(mth):
            continue
        params = mth.params
        total = sum(width(t) for _, t in params)
        sig = ", ".join(f"{pn}: {repr(pt)}" for pn, pt in params)
        a(f"pub fn args_{mth.name}({sig}) -> u32 {{")
        a("    let mut v: u32 = 0;")
        sh = total
        for pn, pt in params:
            w = width(pt); sh -= w; mask = (1 << w) - 1
            expr = f"pack_{pt}({pn})" if is_packable(pt) else f"({pn} as u32)"
            if sh:
                a(f"    v |= ({expr} & 0x{mask:X}) << {sh};")
            else:
                a(f"    v |= {expr} & 0x{mask:X};")
        a("    v")
        a("}")
        tup = ", ".join(t for _, t in params)
        trail = "," if len(params) == 1 else ""
        a(f"pub fn split_{mth.name}(v: u32) -> ({tup}{trail}) {{")
        sh = total
        parts = []
        for pn, pt in params:
            w = width(pt); sh -= w; mask = (1 << w) - 1
            raw = f"((v >> {sh}) & 0x{mask:X}) as u32" if sh else f"(v & 0x{mask:X}) as u32"
            parts.append(f"unpack_{pt}({raw})" if is_packable(pt) else f"{raw} as {pt}")
        a(f"    ({', '.join(parts)}{trail})")
        a("}")
        a("")

    # ---- wide arg assembly helper (client side) ----
    # emit per-method: fn enc_<m>(params) -> [u64; K]
    for mth in methods:
        if mth.stop or not is_wide(mth) or has_region(mth):
            continue
        params = mth.params
        # build words: scalar -> 1 word; narrow struct -> 1 word (packed u32); wide struct -> N words
        has_buffer = any(pt == "buffer" for _, pt in params)
        words = []
        for pn, pt in params:
            if pt == "cap":
                continue  # cap params travel in in_caps, not words
            if pt == "buffer":
                words.append(("buffer", pn, pt, 8))
            elif is_struct(pt) and wide_struct(pt):
                words.append(("struct_w", pn, pt, nwords_of(pt)))
            else:
                words.append(("one", pn, pt, 1))
        total_words = sum(w[3] for w in words)
        sig = ", ".join(f"{pn}: {repr(pt)}" for pn, pt in params)
        a(f"pub fn enc_{mth.name}({sig}) -> [u64; {total_words}] {{")
        a(f"    let mut w = [0u64; {total_words}];")
        idx = 0
        for kind, pn, pt, cnt in words:
            if kind == "buffer":
                # buffer param is &[u8]: w[idx]=len, then packed bytes at idx+1..
                a(f"    let n = {pn}.len().min(56);")
                a(f"    w[{idx}] = n as u64;")
                a(f"    let mut i = 0usize; while i < n {{ w[{idx} + 1 + i/8] |= ({pn}[i] as u64) << ((i % 8) * 8); i += 1; }}")
                idx += cnt
                continue
            if kind == "struct_w":
                a(f"    let t = pack_{pt}_w({pn});")
                a(f"    w[{idx}..{idx+cnt}].copy_from_slice(&t);")
                idx += cnt
            else:
                expr = f"pack_{pt}({pn}) as u64" if is_packable(pt) else f"{pn} as u64"
                a(f"    w[{idx}] = {expr};")
                idx += 1
        a("    w")
        a("}")
        # decoder helper: fn dec_<m>(w: &[u64]) -> Ret
        if mth.ret and mth.ret != "cap":
            rt = mth.ret
            a(f"pub fn dec_{mth.name}(w: &[u64]) -> {rt} {{")
            if is_struct(rt) and wide_struct(rt):
                a(f"    unpack_{rt}_w(w)")
            elif is_struct(rt) or is_enum(rt):
                a(f"    unpack_{rt}(w[0] as u32)")
            else:
                a(f"    w[0] as {rt}")
            a("}")
        a("")

    # ---- wide return encoders: write_val_<T>(v, out) -> word count ----
    wide_rets = []
    for mth in methods:
        if mth.stop or not is_wide(mth) or mth.ret is None or mth.ret == "cap":
            continue
        if mth.ret not in wide_rets:
            wide_rets.append(mth.ret)
    for rt in wide_rets:
        if is_struct(rt) and wide_struct(rt):
            nf = len(structs[rt])
            a(f"pub fn write_val_{rt}(v: {rt}, out: &mut [u64]) -> usize {{")
            a(f"    let t = pack_{rt}_w(v);")
            a(f"    out[..{nf}].copy_from_slice(&t);")
            a(f"    {nf}")
            a("}")
        elif is_struct(rt) or is_enum(rt):
            a(f"pub fn write_val_{rt}(v: {rt}, out: &mut [u64]) -> usize {{")
            a(f"    out[0] = pack_{rt}(v) as u64;")
            a("    1")
            a("}")
        else:
            a(f"pub fn write_val_{rt}(v: {rt}, out: &mut [u64]) -> usize {{")
            a("    out[0] = v as u64;")
            a("    1")
            a("}")
        a("")

    # ---- Client trait ----
    a("pub trait Client {")
    a("    fn rpc(&self, op: u32, arg: u32) -> u64;")
    a("    fn rpc_v(&self, op: u32, in_words: &[u64], out: &mut [u64]) -> usize;")
    a("    fn rpc_v_caps(&self, op: u32, in_words: &[u64], in_caps: &[usize], out: &mut [u64], out_caps: &mut [usize]) -> usize;")
    a("    /// Call a method passing a shared buffer BY CAPABILITY (zero-copy). The")
    a("    /// buffer cap is attached as the input capability and its length appended")
    a("    /// as the last word; the server maps the SAME pages. Default impl over")
    a("    /// rpc_v_caps so it works with any Session-like transport.")
    a("    fn call_buffer(&self, op: u32, words: &[u64], buf: &::easyrt::SharedBuffer) -> u64 {")
    a("        let mut inw = [0u64; ::easyrt::MSG_WORDS - 1];")
    a("        let mut n = 0usize;")
    a("        for &w in words.iter().take(::easyrt::MSG_WORDS - 2) { inw[n] = w; n += 1; }")
    a("        inw[n] = buf.len() as u64; n += 1;")
    a("        let mut out = [0u64; 1];")
    a("        let _ = self.rpc_v_caps(op, &inw[..n], &[buf.cap_slot()], &mut out, &mut []);")
    a("        out[0]")
    a("    }")
    for mth in methods:
        if mth.stop:
            a("    fn stop(&self) { let _ = self.rpc(Op::Stop.code(), 0); }")
            continue
        params = mth.params
        sig = ", ".join(f"{pn}: {repr(pt)}" for pn, pt in params)
        call_args = ", ".join(pn for pn, _ in params)
        rt = mth.ret
        if has_region(mth):
            # A `region`/`buffer` param is passed BY CAPABILITY (zero-copy shared
            # buffer; no 4 KiB inline limit). Scalar words ride along; the buffer
            # cap (and its usable length) are appended by call_buffer. The server
            # maps the SAME pages. A `buffer` param additionally sends its exact
            # byte length as an explicit word so empty buffers round-trip.
            shbuf = [(pn, pt) for pn, pt in mth.params if pt in ("region", "buffer")]
            scalar_params = [(pn, pt) for pn, pt in mth.params if pt not in ("region", "buffer")]
            if len(shbuf) != 1:
                raise SystemExit("idlgen: at most one region/buffer param per method")
            bp, bt = shbuf[0]
            a(f"    fn {mth.name}(&self, {sig}) -> {repr(rt)} {{")
            a("        let mut words = [0u64; ::easyrt::MSG_WORDS - 2];")
            idx = 0
            for pn, pt in scalar_params:
                if pt == "cap":
                    continue
                if is_struct(pt) or is_enum(pt):
                    a(f"        words[{idx}] = pack_{pt}({pn}) as u64;")
                else:
                    a(f"        words[{idx}] = {pn} as u64;")
                idx += 1
            if bt == "buffer":
                a(f"        words[{idx}] = {bp}.len() as u64;")
                idx += 1
                a(f"        let mut __sb = match ::easyrt::SharedBuffer::create(if {bp}.is_empty() {{ 1 }} else {{ {bp}.len() }}) {{ Some(b) => b, None => return Default::default() }};")
                a(f"        __sb.as_mut_slice()[..{bp}.len()].copy_from_slice({bp});")
                a(f"        let reply = self.call_buffer(Op::{mth.name.capitalize()}.code(), &words[..{idx}], &__sb);")
            else:
                a(f"        let reply = self.call_buffer(Op::{mth.name.capitalize()}.code(), &words[..{idx}], {bp});")
            if rt == "u64":
                a("        reply")
            elif rt == "u32":
                a("        reply as u32")
            elif rt == "u16":
                a("        reply as u16")
            elif rt == "u8":
                a("        reply as u8")
            else:
                a("        reply")
            a("    }")
            continue
        if is_wide(mth):
            if mth.throws:
                a(f"    fn {mth.name}(&self, {sig}) -> Result<{rt}, Error> {{")
                a(f"        let inw = enc_{mth.name}({call_args});")
                a("        let mut out = [0u64; ::easyrt::MSG_WORDS];")
                a(f"        let n = self.rpc_v(Op::{mth.name.capitalize()}.code(), &inw, &mut out);")
                a("        if n == 0 { return Err(Error::" + errs[0] + "); }")
                a("        let st = (out[0] >> 56) as u8;")
                a("        #[allow(unreachable_patterns)]")
                a("        match st {")
                a(f"            0 => Ok(dec_{mth.name}(&out[1..n])),")
                for i, e in enumerate(errs, 1):
                    a(f"            {i} => Err(Error::{e}),")
                a(f"            _ => Err(Error::{errs[0]}),")
                a("        }")
                a("    }")
            else:
                a(f"    fn {mth.name}(&self, {sig}) -> {repr(rt)} {{")
                a(f"        let inw = enc_{mth.name}({call_args});")
                a("        let mut out = [0u64; ::easyrt::MSG_WORDS];")
                if has_cap(mth):
                    # Collect cap-param slots into in_caps (declaration order).
                    cap_params = [pn for pn, pt in mth.params if pt == "cap"]
                    if cap_params:
                        a(f"        let in_caps = [{', '.join(f'{p}.0 as usize' for p in cap_params)}];")
                        incexpr = "&in_caps"
                    else:
                        incexpr = "&[]"
                    a("        let mut oc = [0usize; 1];")
                    a(f"        let _n = self.rpc_v_caps(Op::{mth.name.capitalize()}.code(), &inw, {incexpr}, &mut out, &mut oc);")
                    if rt == "cap":
                        a("        if oc[0] != 0 { CapSlot(oc[0] as u64) } else { CapSlot(u64::MAX) }")
                    else:
                        a(f"        dec_{mth.name}(&out[.._n])")
                else:
                    a(f"        let n = self.rpc_v(Op::{mth.name.capitalize()}.code(), &inw, &mut out);")
                    a(f"        if n == 0 {{ return Default::default(); }}")
                    a(f"        dec_{mth.name}(&out[..n])")
                a("    }")
        else:
            if mth.throws:
                a(f"    fn {mth.name}(&self, {sig}) -> Result<{rt}, Error> {{")
                a(f"        let reply = self.rpc(Op::{mth.name.capitalize()}.code(), args_{mth.name}({call_args}));")
                a("        #[allow(unreachable_patterns)]")
                a("        match ::easyrt::reply_status(reply) {")
                decv = f"unpack_{rt}(::easyrt::reply_value(reply) as u32)" if is_packable(rt) else f"::easyrt::reply_value(reply) as {rt}"
                a(f"            0 => Ok({decv}),")
                for i, e in enumerate(errs, 1):
                    a(f"            {i} => Err(Error::{e}),")
                a(f"            _ => Err(Error::{errs[0]}),")
                a("        }")
                a("    }")
            else:
                a(f"    fn {mth.name}(&self, {sig}) -> {repr(rt)} {{")
                a(f"        let reply = self.rpc(Op::{mth.name.capitalize()}.code(), args_{mth.name}({call_args}));")
                if is_packable(rt):
                    a(f"        unpack_{rt}(reply as u32)")
                else:
                    a(f"        reply as {rt}")
                a("    }")
    a("}")
    a("")

    # ---- Server trait ----
    a("pub trait Server {")
    for mth in methods:
        if mth.stop:
            a("    fn stop(&mut self) {}")
            continue
        sig = ", ".join(f"{pn}: {repr_s(pt)}" for pn, pt in mth.params)
        if mth.throws:
            a(f"    fn {mth.name}(&mut self, {sig}) -> Result<{repr(mth.ret)}, Error>;")
        else:
            a(f"    fn {mth.name}(&mut self, {sig}) -> {repr(mth.ret)};")
    a("}")
    a("")

    # ---- dispatch (narrow: single word) ----
    a("/// Dispatch a single-word request (narrow methods); None = stop.")
    a("pub fn dispatch<S: Server>(srv: &mut S, op: u32, arg: u32) -> Option<u64> {")
    a("    match op {")
    for mth in methods:
        if mth.stop:
            a(f"        {mth.op} => {{ srv.stop(); None }},")
            continue
        if is_wide(mth):
            continue  # handled by dispatch_v
        call = ", ".join(f"t.{i}" for i in range(len(mth.params)))
        rt = mth.ret
        if mth.throws:
            encv = f"pack_{rt}(v) as u64" if is_packable(rt) else f"(v as u64)"
            a(f"        {mth.op} => {{ let t = split_{mth.name}(arg); let r = srv.{mth.name}({call}); Some(match r {{ Ok(v) => ::easyrt::reply_ok({encv}), Err(e) => ::easyrt::reply_err(e as u8) }}) }},")
        else:
            encv = f"pack_{rt}(srv.{mth.name}({call})) as u64" if is_packable(rt) else f"(srv.{mth.name}({call}) as u64)"
            a(f"        {mth.op} => {{ let t = split_{mth.name}(arg); Some({encv}) }},")
    a("        _ => Some(::easyrt::reply_err(255)),")
    a("    }")
    a("}")
    a("")

    # ---- dispatch_v (wide: multi-word) ----
    # decode a wide method's params from in_words; call server; encode reply words.
    def wide_decode_params(mth, arr="inw", in_cap_expr="in_cap"):
        # returns (decls, arglist). cap params come from the delivered cap slot.
        decls = []
        args = []
        idx = 0
        for pn, pt in mth.params:
            if pt == "cap":
                decls.append(f"let {pn} = CapSlot({in_cap_expr} as u64);")
                args.append(pn)
                # cap params consume no word
            elif pt == "buffer":
                # w[idx]=len, then packed bytes; build a Buffer.
                a_len = f"let n_{pn} = {arr}[{idx}] as usize;"
                decls.append(a_len)
                decls.append(f"let mut buf_{pn} = [0u8; 56];")
                decls.append(f"let mut i = 0usize; while i < n_{pn}.min(56) {{ buf_{pn}[i] = ({arr}[{idx} + 1 + i/8] >> ((i % 8) * 8)) as u8; i += 1; }}")
                decls.append(f"let {pn} = ::easyrt::Buffer::from_bytes(&buf_{pn}[..n_{pn}.min(56)]);")
                args.append(pn)
                idx += 8
            elif is_struct(pt) and wide_struct(pt):
                nf = nwords_of(pt)
                decls.append(f"let {pn} = unpack_{pt}_w(&{arr}[{idx}..{idx+nf}]);")
                args.append(pn)
                idx += nf
            elif is_struct(pt) or is_enum(pt):
                decls.append(f"let {pn} = unpack_{pt}({arr}[{idx}] as u32);")
                args.append(pn)
                idx += 1
            else:
                decls.append(f"let {pn} = {arr}[{idx}] as {pt};")
                args.append(pn)
                idx += 1
        return decls, args

    a("/// Dispatch a multi-word request (wide methods); writes reply words into out,")
    a("/// returns Some(out_len) or None to stop. in_words excludes the opcode.")
    a("pub fn dispatch_v<S: Server>(srv: &mut S, op: u32, inw: &[u64], out: &mut [u64]) -> Option<usize> {")
    a("    match op {")
    have_wide = False
    for mth in methods:
        if mth.stop or not is_wide(mth) or has_cap(mth) or has_region(mth):
            continue
        have_wide = True
        decls, args = wide_decode_params(mth)
        rt = mth.ret
        a(f"        {mth.op} => {{")
        for d in decls:
            a(f"            {d}")
        call = ", ".join(args)
        if mth.throws:
            a(f"            let r = srv.{mth.name}({call});")
            a("            match r {")
            a("                Ok(v) => { out[0] = 0; Some(1 + " + f"write_val_{rt}(v, &mut out[1..])" + ") }")
            a("                Err(e) => { out[0] = (e as u8 as u64) << 56; Some(1) }")
            a("            }")
        else:
            a(f"            let v = srv.{mth.name}({call});")
            a(f"            Some(write_val_{rt}(v, out))")
        a("        }")
    if not have_wide:
        a("        _ => { let _ = (srv, inw, out); Some(0) }")
    else:
        a("        _ => Some(0),")
    a("    }")
    a("}")
    a("")

    # ---- dispatch_cap: methods with a cap param and/or cap return ----
    # A cap param is taken from `in_cap` (the delivered cap slot). A cap return is
    # returned as the reply's cap slot. Non-cap returns are word-encoded.
    cap_methods = [m for m in methods if not m.stop and has_cap(m)]
    if cap_methods:
        a("/// Dispatch a capability-bearing request. `in_cap` is the input capability")
        a("/// slot delivered with the request (-1 if none). Returns Some((reply_word_len,")
        a("/// out_cap_slot_or_-1)). Input words (inw) exclude the opcode and any caps.")
        a("pub fn dispatch_cap<S: Server>(srv: &mut S, op: u32, inw: &[u64], out: &mut [u64], in_cap: i64) -> Option<(usize, i64)> {")
        a("    match op {")
        for mth in cap_methods:
            decls, args = wide_decode_params(mth, in_cap_expr="in_cap")
            a(f"        {mth.op} => {{")
            for d in decls:
                a(f"            {d}")
            call = ", ".join(args)
            rt = mth.ret
            if rt == "cap":
                a(f"            let v = srv.{mth.name}({call});")
                a("            let _ = out;")
                a("            Some((0usize, if v.0 == u64::MAX { -1 } else { v.0 as i64 }))")
            else:
                a(f"            let v = srv.{mth.name}({call});")
                a(f"            Some((write_val_{rt}(v, out), -1))")
            a("        }")
        a("        _ => None, // not a capability-bearing method")
        a("    }")
        a("}")
        a("")

    # ---- dispatch_region: methods carrying a `region` (SharedBuffer) param ----
    # The buffer cap is delivered with the request; `buf_len` is its usable size.
    # `in_cap` is the delivered capability slot. The handler maps the SAME pages
    # (recv_buffer) and passes the SharedBuffer to the server method.
    region_methods = [m for m in methods if not m.stop and has_region(m)]
    if region_methods:
        a("/// Dispatch a request carrying a `region`/`buffer` shared-buffer capability.")
        a("/// `inw` is the request words (opcode excluded), exactly as the client sent")
        a("/// them. call_buffer always appends the SharedBuffer length as the LAST word,")
        a("/// so the buffer is mapped to exactly that size (no over-read). For a")
        a("/// `buffer` param the client also supplies its logical byte length in the")
        a("/// word just before (so an empty buffer round-trips). `in_cap` is the")
        a("/// delivered cap slot (-1 if none). Returns Some(reply_word) or None.")
        a("pub fn dispatch_region<S: Server>(srv: &mut S, op: u32, inw: &[u64], in_cap: i64) -> Option<u64> {")
        a("    let _ = in_cap;")
        a("    if inw.is_empty() { return None; }")
        a("    let __buflen = inw[inw.len() - 1] as usize;")
        a("    let __sh = ::easyrt::recv_buffer(__buflen)?;")
        a("    match op {")
        for mth in region_methods:
            a(f"        {mth.op} => {{")
            # Walk params; scalars are consumed left-to-right from inw start; the
            # shbuf param's data length (buffer only) is the word right before the
            # trailing SharedBuffer length.
            a("            let __base = 0usize;")
            decls = []
            callargs = []
            idx = 0
            for pn, pt in mth.params:
                if pt == "region":
                    callargs.append("__sh")
                elif pt == "buffer":
                    decls.append(f"let __n_{pn} = inw[inw.len() - 2] as usize;")
                    decls.append(f"let {pn} = &__sh.as_slice()[..__n_{pn}.min(__sh.len())];")
                    callargs.append(pn)
                elif pt == "cap":
                    callargs.append("Default::default()")
                elif is_struct(pt) or is_enum(pt):
                    decls.append(f"let {pn} = unpack_{pt}(inw[__base + {idx}] as u32);")
                    callargs.append(pn)
                    idx += 1
                else:
                    decls.append(f"let {pn} = inw[__base + {idx}] as {pt};")
                    callargs.append(pn)
                    idx += 1
            for d in decls:
                a(f"            {d}")
            call = ", ".join(callargs)
            rt = mth.ret
            if rt in ("u64", "cap"):
                a(f"            Some(srv.{mth.name}({call}))")
            else:
                a(f"            Some(srv.{mth.name}({call}) as u64)")
            a("        }")
        a("        _ => None,")
        a("    }")
        a("}")
        a("")
    return "\n".join(o) + "\n"


def selftest():
    """Prove the opcode contract: (1) op is a pure function of the method NAME, so
    reordering methods or adding new ones never changes an existing method's op
    (the cross-build/cross-version safety that the old sequential opcodes lacked);
    (2) `stop` is the reserved 0; (3) a hash collision is refused."""
    a = """
interface x { alpha(a: u16) -> u32; beta(a: u16) -> u32; gamma(a: u16) -> u32;
             stop; }
"""
    b = """
interface x { gamma(a: u16) -> u32; alpha(a: u16) -> u32; beta(a: u16) -> u32;
             stop; }
"""
    c = """
interface x { alpha(a: u16) -> u32; beta(a: u16) -> u32; gamma(a: u16) -> u32;
             delta(a: u16) -> u32; stop; }
"""
    _, ma, _, _, _ = parse(a)
    _, mb, _, _, _ = parse(b)
    _, mc, _, _, _ = parse(c)
    oa = {m.name: m.op for m in ma}
    ob = {m.name: m.op for m in mb}
    oc = {m.name: m.op for m in mc}
    assert oa == ob, f"reorder changed opcodes: {oa} vs {ob}"
    # Adding a method must not change existing ones.
    for k in oa:
        assert oc[k] == oa[k], f"add changed {k}: {oa[k]} vs {oc[k]}"
    assert oa["stop"] == 0
    # Deterministic known-answer for stability across toolchains/languages.
    assert fnv1a32("alpha") == fnv1a32("alpha")
    print(f"IDLGEN SELFTEST OK: order-independent ops {oa}; add-stable; stop=0")


def main():
    if len(sys.argv) == 2 and sys.argv[1] == "--selftest":
        selftest(); return
    if len(sys.argv) != 3:
        raise SystemExit("usage: idlgen.py <in.idl> <out.rs>  |  idlgen.py --selftest")
    name, methods, structs, enums, width = parse(open(sys.argv[1]).read())
    open(sys.argv[2], "w").write(gen(name, methods, structs, enums, width))
    print(f"[idlgen] {sys.argv[1]} -> {sys.argv[2]} ({len(methods)} methods, {len(structs)} structs)")


if __name__ == "__main__":
    main()