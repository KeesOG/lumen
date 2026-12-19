//! Read-only ext4 images filled from a file tree (D54 (1): the verified part of a `.lum`). Same filesystem as
//! [`crate::format`] without a journal (nothing writes to it), every inode table written whole, sized to what it
//! holds. Files are contiguous runs of at most [`IN_INODE_EXTENTS`] x 128 MiB; directories are linear blocks.
//! Built on a developer's machine (`xtask lum`); the phone only reads the result, through dm-verity.

use super::*;

/// A file tree: names (no `/`, no NUL, at most 255 bytes) to entries.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Dir(Vec<(String, Entry)>),
    File { data: Vec<u8>, exec: bool },
}

/// What the caller chooses: fixed values give the same image for the same tree.
pub struct ImageParams<'a> {
    pub uuid: [u8; 16],
    pub hash_seed: [u8; 16],
    pub time: u32,
    pub label: &'a str,
}

/// One inode to write: its number, the entry, and where it is in the tree.
struct Node<'t> {
    ino: u32,
    parent: u32,
    entry: &'t Entry,
    /// For a directory: its children's inode numbers, in entry order.
    children: Vec<u32>,
}

fn check_name(n: &str) -> io::Result<()> {
    if n.is_empty() || n.len() > 255 || n == "." || n == ".." || n.bytes().any(|b| b == b'/' || b == 0) {
        return Err(bad("ext4 image: a name is empty, too long, `.`/`..`, or holds `/` or NUL"));
    }
    Ok(())
}

/// The directory's entries packed into blocks: each a list of (inode, name, type).
fn dir_blocks<'a>(me: u32, parent: u32, kids: &'a [(String, Entry)], inos: &[u32]) -> Vec<Vec<(u32, &'a str, u8)>> {
    let mut all: Vec<(u32, &str, u8)> = vec![(me, ".", FT_DIR), (parent, "..", FT_DIR)];
    for ((name, e), &ino) in kids.iter().zip(inos) {
        all.push((ino, name.as_str(), if matches!(e, Entry::Dir(_)) { FT_DIR } else { FT_FILE }));
    }
    let mut blocks = vec![Vec::new()];
    let mut used = 0usize;
    for e in all {
        let len = dir_entry_len(e.1);
        if used.saturating_add(len) > DIR_ROOM {
            blocks.push(Vec::new());
            used = 0;
        }
        used = used.saturating_add(len);
        if let Some(b) = blocks.last_mut() {
            b.push(e);
        }
    }
    blocks
}

/// Runs of blocks (start, length), in a file's order.
type Runs = Vec<(u32, u32)>;

/// Where everything goes: the smallest layout (in steps of 1/8) that holds inodes 1..=`last_ino` and a run list for
/// each node's `wanted` blocks, given out first-fit in node order, then lost+found's one block (the last list).
/// A pure function of its arguments: [`build`] writes by it and [`check`] proves an image against it.
fn place(wanted: &[u32], last_ino: u32) -> io::Result<(Layout, Vec<Runs>)> {
    let data: u64 = wanted.iter().map(|&b| u64::from(b)).sum();
    let mut bytes = (data.saturating_add(64).saturating_mul(BLOCK)).max(MIN_IMAGE_BLOCKS * BLOCK);
    loop {
        let l = plan_with(bytes, false, u64::from(last_ino) + 1)?;
        let mut a = Alloc { blocks: l.blocks, used: l.used.clone() };
        // plan's root and lost+found blocks are given out again below with the rest.
        a.used.retain(|&r| r != (l.root_block, 1) && r != (l.lpf_block, 1));
        let runs: Option<Vec<Runs>> = wanted
            .iter()
            .map(|&n| {
                let mut left = n;
                let mut v = Vec::new();
                while left > 0 {
                    let len = left.min(MAX_EXTENT);
                    v.push((a.take(len, 0)?, len));
                    left = left.saturating_sub(len);
                }
                Some(v)
            })
            .collect();
        let lpf = a.take(1, 0);
        match (runs, lpf) {
            (Some(mut r), Some(lpf))
                if u64::from(l.inodes_per_group).saturating_mul(u64::from(l.groups)) > u64::from(last_ino) =>
            {
                r.push(vec![(lpf, 1)]);
                return Ok((Layout { used: a.used, ..l }, r));
            }
            _ => bytes = bytes.saturating_add((bytes / 8).max(16 * BLOCK)),
        }
    }
}

/// Greedy packing of directory entries into blocks, by entry length: how many entries each block holds.
fn pack(lens: impl Iterator<Item = usize>) -> Vec<usize> {
    let mut blocks = vec![0usize];
    let mut used = 0usize;
    for len in lens {
        if used.saturating_add(len) > DIR_ROOM {
            blocks.push(0);
            used = 0;
        }
        used = used.saturating_add(len);
        if let Some(b) = blocks.last_mut() {
            *b = b.saturating_add(1);
        }
    }
    blocks
}

/// Builds the image. Its length is a multiple of [`BLOCK`].
pub fn build(root: &[(String, Entry)], p: &ImageParams) -> io::Result<Vec<u8>> {
    if p.label.len() > 16 {
        return Err(bad("ext4: the label is longer than 16 bytes"));
    }
    let root_entry = Entry::Dir(root.to_vec());
    // Inodes in tree order: root 2, lost+found 11, then 12, 13, …
    let mut nodes: Vec<Node> = vec![Node { ino: ROOT_INO, parent: ROOT_INO, entry: &root_entry, children: vec![] }];
    let mut next = FIRST_INO + 1;
    let mut i = 0;
    while let Some(node) = nodes.get(i) {
        let parent = node.ino;
        if let Entry::Dir(kids) = node.entry {
            let mut seen = std::collections::HashSet::new();
            let mut children = Vec::new();
            for (name, e) in kids {
                check_name(name)?;
                if !seen.insert(name.as_str()) || (parent == ROOT_INO && name == "lost+found") {
                    return Err(bad("ext4 image: a name appears twice in one directory"));
                }
                children.push(next);
                nodes.push(Node { ino: next, parent, entry: e, children: vec![] });
                next = next.checked_add(1).ok_or(bad("ext4 image: too many files"))?;
            }
            if let Some(node) = nodes.get_mut(i) {
                node.children = children;
            }
        }
        i = i.saturating_add(1);
    }
    let last_ino = next.saturating_sub(1);
    let need = |n: &Node| -> io::Result<u32> {
        Ok(match n.entry {
            Entry::File { data, .. } => {
                let b = (data.len() as u64).div_ceil(BLOCK);
                if b > u64::from(MAX_EXTENT).saturating_mul(IN_INODE_EXTENTS as u64) {
                    return Err(bad("ext4 image: a file is larger than 512 MiB"));
                }
                b as u32
            }
            Entry::Dir(kids) => {
                let mut kids_with_root_lpf = kids.clone();
                if n.ino == ROOT_INO {
                    kids_with_root_lpf.push(("lost+found".into(), Entry::Dir(vec![])));
                }
                dir_blocks(n.ino, n.parent, &kids_with_root_lpf, &vec![0; kids_with_root_lpf.len()]).len() as u32
            }
        })
    };
    let wanted: Vec<u32> = nodes.iter().map(need).collect::<io::Result<_>>()?;

    let (l, runs) = place(&wanted, last_ino)?;
    let Some((lpf_runs, node_runs)) = runs.split_last() else { return Err(bad("ext4 image: no layout")) };

    let mut img = Img(vec![0u8; l.blocks as usize * BS]);
    let seed = crc32c(!0, &p.uuid);
    let block = |n: u32| u64::from(n) * BLOCK;
    let mut dirs = vec![0u16; l.groups as usize];
    let group_of = |ino: u32| ino.saturating_sub(1).checked_div(l.inodes_per_group).unwrap_or(0) as usize;
    let put_inode = |img: &mut Img, ino: u32, i: &Inode| -> io::Result<()> {
        let g = group_of(ino);
        let idx = u64::from(ino.saturating_sub(1).checked_rem(l.inodes_per_group).unwrap_or(0));
        let table = *l.inode_table.get(g).ok_or(bad("ext4 image: inode out of range"))?;
        img.write_at(
            block(table).saturating_add(idx.saturating_mul(INODE_SIZE as u64)),
            &inode_bytes(ino, i, p.time, seed),
        )
    };
    let lpf_block = lpf_runs.first().map_or(0, |r| r.0);
    for (n, runs) in nodes.iter().zip(node_runs) {
        let blocks: u32 = runs.iter().map(|r| r.1).sum();
        let i = match n.entry {
            Entry::File { data, exec } => {
                let mut at = 0usize;
                for &(start, len) in runs {
                    let part = data.get(at..).unwrap_or_default();
                    let part = part.get(..(len as usize).saturating_mul(BS)).unwrap_or(part);
                    img.write_at(block(start), part)?;
                    at = at.saturating_add(part.len());
                }
                let mode = if *exec { 0o100755 } else { 0o100644 };
                Inode { mode, links: 1, size: data.len() as u64, blocks, extents: runs.clone() }
            }
            Entry::Dir(kids) => {
                let mut kids = kids.clone();
                let mut inos = n.children.clone();
                if n.ino == ROOT_INO {
                    kids.push(("lost+found".into(), Entry::Dir(vec![])));
                    inos.push(LPF_INO);
                }
                let packed = dir_blocks(n.ino, n.parent, &kids, &inos);
                let mut targets = runs.iter().flat_map(|&(s, len)| s..s.saturating_add(len));
                for b in &packed {
                    let t = targets.next().ok_or(bad("ext4 image: directory runs"))?;
                    img.write_at(block(t), &dir_block_typed(n.ino, b, seed))?;
                }
                let subdirs = kids.iter().filter(|(_, e)| matches!(e, Entry::Dir(_))).count() as u16;
                if let Some(d) = dirs.get_mut(group_of(n.ino)) {
                    *d = d.saturating_add(1);
                }
                Inode {
                    mode: 0o040755,
                    links: subdirs.saturating_add(2),
                    size: block(blocks),
                    blocks,
                    extents: runs.clone(),
                }
            }
        };
        put_inode(&mut img, n.ino, &i)?;
    }
    let lpf = Inode { mode: 0o040700, links: 2, size: BLOCK, blocks: 1, extents: vec![(lpf_block, 1)] };
    put_inode(&mut img, LPF_INO, &lpf)?;
    img.write_at(block(lpf_block), &dir_block(LPF_INO, &[(LPF_INO, "."), (ROOT_INO, "..")], seed))?;
    if let Some(d) = dirs.first_mut() {
        *d = d.saturating_add(1);
    }
    let meta = Meta {
        uuid: p.uuid,
        hash_seed: p.hash_seed,
        time: p.time,
        label: p.label,
        reserved_gid: 0,
        zeroed: true,
        last_ino,
        dirs: &dirs,
    };
    let mut l = l;
    l.reserved_blocks = 0;
    write_meta(&mut img, &l, &meta)?;
    Ok(img.0)
}

/// An image in memory.
struct Img(Vec<u8>);

impl Disk for Img {
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        let at = usize::try_from(offset).map_err(|_| bad("ext4 image: offset"))?;
        let dst = at.checked_add(data.len()).and_then(|end| self.0.get_mut(at..end));
        let dst = dst.ok_or(bad("ext4 image: write past the end"))?;
        dst.copy_from_slice(data);
        Ok(())
    }
}

/// Where [`check`] reads an image from: the phone reads it through dm-verity, so the bytes proven are the bytes
/// the kernel mounts, and they cannot change in between.
pub trait Source {
    /// Fills `buf` from `offset`, or fails.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

impl Source for File {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.read_exact_at(buf, offset)
    }
}

impl Source for [u8] {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let part = usize::try_from(offset)
            .ok()
            .and_then(|at| self.get(at..at.checked_add(buf.len())?))
            .ok_or(io::Error::from(io::ErrorKind::UnexpectedEof))?;
        buf.copy_from_slice(part);
        Ok(())
    }
}

/// A [`Disk`] that writes nothing: it holds the image and fails where the writer's bytes are not the image's.
struct Same<'s, S: Source + ?Sized>(&'s S);

impl<S: Source + ?Sized> Disk for Same<'_, S> {
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        let mut have = vec![0u8; data.len()];
        self.0.read_at(offset, &mut have)?;
        if have != data {
            return Err(bad(&format!("block {} is not what Lumen's writer makes", offset / BLOCK)));
        }
        Ok(())
    }
}

/// What [`check`] proved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proven {
    pub blocks: u32,
    pub files: u32,
    pub dirs: u32,
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// What an inode on the image says of itself, as far as the check needs it to write the inode again.
struct Seen {
    mode: u16,
    size: u64,
    extents: Vec<(u32, u32)>,
}

fn seen(raw: &[u8]) -> Option<Seen> {
    let size = u64::from(le32(raw, 0x04)?) | u64::from(le32(raw, 0x6C)?) << 32;
    let n = usize::from(le16(raw, 0x2A)?);
    if n > IN_INODE_EXTENTS {
        return None;
    }
    let mut extents = Vec::with_capacity(n);
    for k in 0..n {
        let at = 0x34usize.checked_add(k.checked_mul(12)?)?;
        extents.push((le32(raw, at.checked_add(8)?)?, u32::from(le16(raw, at.checked_add(4)?)?)));
    }
    Some(Seen { mode: le16(raw, 0)?, size, extents })
}

/// One directory block's entries (inode, name, type), read strictly: every entry whole, aligned, named, inside
/// the room before the checksum tail.
fn entries(block: &[u8]) -> Option<Vec<(u32, String, u8)>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < DIR_ROOM {
        let ino = le32(block, at)?;
        let len = usize::from(le16(block, at.checked_add(4)?)?);
        let name_len = usize::from(*block.get(at.checked_add(6)?)?);
        let kind = *block.get(at.checked_add(7)?)?;
        let name_at = at.checked_add(8)?;
        let end = at.checked_add(len)?;
        if ino == 0 || len < 8usize.checked_add(name_len)? || !len.is_multiple_of(4) || end > DIR_ROOM {
            return None;
        }
        let name = std::str::from_utf8(block.get(name_at..name_at.checked_add(name_len)?)?).ok()?;
        out.push((ino, name.to_string(), kind));
        at = end;
    }
    Some(out)
}

/// One node of the tree as the image holds it.
struct Found {
    ino: u32,
    parent: u32,
    dir: bool,
    mode: u16,
    links: u16,
    size: u64,
    extents: Vec<(u32, u32)>,
}

/// D95: proves that the `bytes` bytes of `src` are exactly an image [`build`] makes: the file tree is read with a
/// strict reader, then every block the kernel's ext4 code will interpret (superblock and its copies, group
/// descriptors, bitmaps, every inode of every inode table, every directory block) is made again by the writer
/// from that tree and must be the image's, byte for byte, at the place the writer's own layout puts it. So no
/// journal, extent tree, xattr, hashed directory, link, special file, flag or field value reaches the kernel that
/// Lumen's writer does not make. Not read: file contents and unused blocks (the kernel hands those on as data).
/// The attacker this stops: anyone may sign an app (D54), so anyone could hand the kernel a filesystem built to
/// hit a bug in its ext4 code, at install, outside every sandbox.
pub fn check<S: Source + ?Sized>(src: &S, bytes: u64) -> Result<Proven, String> {
    check_inner(src, bytes).map(|(p, _, _)| p).map_err(|e| format!("ext4 image: {e}"))
}

fn check_inner<S: Source + ?Sized>(src: &S, bytes: u64) -> Result<(Proven, Layout, Runs), String> {
    let short = || "a field is cut short".to_string();
    let io = |e: io::Error| e.to_string();
    if !bytes.is_multiple_of(BLOCK) {
        return Err("not whole blocks".into());
    }
    let blocks = u32::try_from(bytes / BLOCK).map_err(|_| "too large")?;
    // The values the writer was free to choose, from the superblock; all else it writes follows from the tree.
    let mut sb = [0u8; 1024];
    src.read_at(1024, &mut sb).map_err(io)?;
    let inodes = le32(&sb, 0x00).ok_or_else(short)?;
    let free_inodes = le32(&sb, 0x10).ok_or_else(short)?;
    let time = le32(&sb, 0x30).ok_or_else(short)?;
    let last_ino = inodes.checked_sub(free_inodes).filter(|&n| n >= FIRST_INO).ok_or("inode counts")?;
    let uuid: [u8; 16] = sb.get(0x68..0x78).and_then(|b| b.try_into().ok()).ok_or_else(short)?;
    let hash_seed: [u8; 16] = sb.get(0xEC..0xFC).and_then(|b| b.try_into().ok()).ok_or_else(short)?;
    let label = sb.get(0x78..0x88).ok_or_else(short)?;
    let label = label.split(|&b| b == 0).next().unwrap_or_default();
    let label = std::str::from_utf8(label).map_err(|_| "label")?;
    let seed = crc32c(!0, &uuid);

    let l = plan_with(bytes, false, u64::from(last_ino) + 1).map_err(io)?;
    let ipg = l.inodes_per_group;
    if l.blocks != blocks || ipg.checked_mul(l.groups) != Some(inodes) || ipg == 0 {
        return Err("not the size and inode count Lumen's writer gives this tree".into());
    }
    let inode_at = |ino: u32| -> Option<u64> {
        let i = ino.checked_sub(1)?;
        let table = u64::from(*l.inode_table.get(usize::try_from(i.checked_div(ipg)?).ok()?)?);
        table.checked_mul(BLOCK)?.checked_add(u64::from(i.checked_rem(ipg)?).checked_mul(INODE_SIZE as u64)?)
    };
    let read_inode = |ino: u32| -> Result<Seen, String> {
        let mut raw = [0u8; INODE_SIZE];
        src.read_at(inode_at(ino).ok_or("inode out of range")?, &mut raw).map_err(io)?;
        let s = seen(&raw).ok_or(format!("inode {ino} is not one Lumen's writer makes"))?;
        for &(start, len) in &s.extents {
            if len == 0 || len > MAX_EXTENT || start.checked_add(len).is_none_or(|end| end > blocks) {
                return Err(format!("inode {ino}: blocks outside the image"));
            }
        }
        Ok(s)
    };

    // The tree, breadth first, exactly as the writer numbers it: root 2, then 12, 13, … in entry order.
    let mut nodes =
        vec![Found { ino: ROOT_INO, parent: ROOT_INO, dir: true, mode: 0, links: 0, size: 0, extents: vec![] }];
    let mut wanted: Vec<u32> = Vec::new();
    let mut next = FIRST_INO + 1;
    let mut i = 0usize;
    let mut block = vec![0u8; BS];
    while let Some(n) = nodes.get(i) {
        let (ino, parent, dir) = (n.ino, n.parent, n.dir);
        let s = read_inode(ino)?;
        let held: u64 = s.extents.iter().map(|r| u64::from(r.1)).sum();
        let held32 = u32::try_from(held).map_err(|_| "a file too large")?;
        let links = if dir {
            if s.mode != 0o040755 || held == 0 || s.size != held.saturating_mul(BLOCK) {
                return Err(format!("inode {ino} is not a directory Lumen's writer makes"));
            }
            // Its blocks: each read strictly, written again from what was read, and compared.
            let mut all: Vec<(u32, String, u8)> = Vec::new();
            let mut per_block = Vec::new();
            for &(start, len) in &s.extents {
                for b in start..start.saturating_add(len) {
                    src.read_at(u64::from(b) * BLOCK, &mut block).map_err(io)?;
                    let es = entries(&block).ok_or(format!("directory block {b} is not a plain list"))?;
                    let typed: Vec<(u32, &str, u8)> = es.iter().map(|(i, n, k)| (*i, n.as_str(), *k)).collect();
                    if dir_block_typed(ino, &typed, seed) != block {
                        return Err(format!("directory block {b} is not what Lumen's writer makes"));
                    }
                    per_block.push(es.len());
                    all.extend(es);
                    // Every entry but `.`, `..` and lost+found is an inode of its own.
                    if all.len() as u64 > u64::from(inodes) + 3 {
                        return Err("more names than inodes".into());
                    }
                }
            }
            if pack(all.iter().map(|e| dir_entry_len(&e.1))) != per_block {
                return Err(format!("directory {ino} is not packed as Lumen's writer packs"));
            }
            let mut kids = all.into_iter();
            let (me, up) = (kids.next(), kids.next());
            if me != Some((ino, ".".into(), FT_DIR)) || up != Some((parent, "..".into(), FT_DIR)) {
                return Err(format!("directory {ino}: `.` and `..`"));
            }
            let mut kids: Vec<_> = kids.collect();
            let mut subdirs = 0u16;
            if ino == ROOT_INO {
                if kids.pop() != Some((LPF_INO, "lost+found".into(), FT_DIR)) {
                    return Err("the root does not end with lost+found".into());
                }
                subdirs = 1;
            }
            let mut names = std::collections::HashSet::new();
            for (child, name, kind) in &kids {
                let plain = check_name(name).is_ok() && !(ino == ROOT_INO && name == "lost+found");
                if !plain || !names.insert(name.as_str()) || *child != next || next > last_ino {
                    return Err(format!("directory {ino}: entry {name:?} is not one Lumen's writer makes"));
                }
                let is_dir = match *kind {
                    FT_DIR => true,
                    FT_FILE => false,
                    _ => return Err(format!("directory {ino}: {name:?} is neither a file nor a directory")),
                };
                subdirs = subdirs.checked_add(u16::from(is_dir)).ok_or("too many directories in one")?;
                nodes.push(Found { ino: next, parent: ino, dir: is_dir, mode: 0, links: 0, size: 0, extents: vec![] });
                next = next.checked_add(1).ok_or("inode numbers")?;
            }
            subdirs.checked_add(2).ok_or("too many directories in one")?
        } else {
            let need = s.size.div_ceil(BLOCK);
            if !matches!(s.mode, 0o100644 | 0o100755) || need != held {
                return Err(format!("inode {ino} is not a file Lumen's writer makes"));
            }
            1
        };
        wanted.push(held32);
        if let Some(n) = nodes.get_mut(i) {
            (n.mode, n.links, n.size, n.extents) = (s.mode, links, s.size, s.extents);
        }
        i = i.checked_add(1).ok_or("too many files")?;
    }
    if next.checked_sub(1) != Some(last_ino) {
        return Err("inodes in use that no directory names".into());
    }
    if wanted.iter().map(|&b| u64::from(b)).sum::<u64>() >= u64::from(blocks) {
        return Err("files share blocks".into());
    }

    // Every run where the writer's own placement puts it: nothing overlaps, nothing is left over.
    let (placed, runs) = place(&wanted, last_ino).map_err(io)?;
    let same_layout = placed.blocks == l.blocks
        && placed.inode_table == l.inode_table
        && placed.block_bitmap == l.block_bitmap
        && placed.inode_bitmap == l.inode_bitmap;
    let Some((lpf_runs, node_runs)) = runs.split_last() else { return Err("no layout".into()) };
    if !same_layout || node_runs.len() != nodes.len() || nodes.iter().zip(node_runs).any(|(n, r)| n.extents != *r) {
        return Err("blocks are not where Lumen's writer puts them".into());
    }
    let lpf_block = lpf_runs.first().map_or(0, |r| r.0);
    let mut same = Same(src);
    same.write_at(u64::from(lpf_block) * BLOCK, &dir_block(LPF_INO, &[(LPF_INO, "."), (ROOT_INO, "..")], seed))
        .map_err(io)?;

    // Every inode of every table: the tree's written again, all others empty.
    let lpf = Inode { mode: 0o040700, links: 2, size: BLOCK, blocks: 1, extents: vec![(lpf_block, 1)] };
    let mut dirs = vec![0u16; l.groups as usize];
    let mut count_dir = |ino: u32| {
        if let Some(d) = ino.checked_sub(1).and_then(|i| dirs.get_mut(i.checked_div(ipg)? as usize)) {
            *d = d.saturating_add(1);
        }
    };
    count_dir(LPF_INO);
    nodes.iter().filter(|n| n.dir).for_each(|n| count_dir(n.ino));
    let node_of = |ino: u32| match ino {
        ROOT_INO => nodes.first(),
        _ => ino.checked_sub(FIRST_INO).filter(|&k| k > 0).and_then(|k| nodes.get(k as usize)),
    };
    let mut ino = 0u32;
    for &table in &l.inode_table {
        for b in 0..l.itable_blocks {
            let mut want = vec![0u8; BS];
            for slot in want.as_chunks_mut::<INODE_SIZE>().0 {
                ino = ino.checked_add(1).ok_or("inode numbers")?;
                let made = match (ino, node_of(ino)) {
                    (LPF_INO, _) => Some(inode_bytes(ino, &lpf, time, seed)),
                    (_, Some(n)) => {
                        let blocks = n.extents.iter().map(|r| r.1).sum();
                        let i =
                            Inode { mode: n.mode, links: n.links, size: n.size, blocks, extents: n.extents.clone() };
                        Some(inode_bytes(ino, &i, time, seed))
                    }
                    _ => None,
                };
                if let Some(m) = made {
                    slot.copy_from_slice(&m);
                }
            }
            same.write_at(u64::from(table).saturating_add(u64::from(b)).saturating_mul(BLOCK), &want).map_err(io)?;
        }
    }

    // Bitmaps, descriptors, the superblock and its copies: the writer's, from the layout proven above.
    let meta = Meta { uuid, hash_seed, time, label, reserved_gid: 0, zeroed: true, last_ino, dirs: &dirs };
    let placed = Layout { reserved_blocks: 0, ..placed };
    write_meta(&mut same, &placed, &meta).map_err(io)?;

    let dirs = nodes.iter().filter(|n| n.dir).count();
    let file_runs = nodes.iter().filter(|n| !n.dir).flat_map(|n| n.extents.iter().copied()).collect();
    let proven = Proven { blocks, files: nodes.len().saturating_sub(dirs) as u32, dirs: dirs as u32 };
    Ok((proven, placed, file_runs))
}

/// A tree from a directory on disk (dev machines: `xtask lum`). Executable bits are kept; symlinks and special
/// files are refused. Entries are sorted by name, so the same directory makes the same image.
pub fn from_dir(path: &std::path::Path) -> io::Result<Vec<(String, Entry)>> {
    use std::os::unix::fs::PermissionsExt;
    let mut out = Vec::new();
    for e in std::fs::read_dir(path)? {
        let e = e?;
        let name = e.file_name().into_string().map_err(|_| bad("ext4 image: a name is not UTF-8"))?;
        let t = e.file_type()?;
        let entry = if t.is_dir() {
            Entry::Dir(from_dir(&e.path())?)
        } else if t.is_file() {
            Entry::File { data: std::fs::read(e.path())?, exec: e.metadata()?.permissions().mode() & 0o111 != 0 }
        } else {
            return Err(bad(&format!("ext4 image: {} is neither a file nor a directory", e.path().display())));
        };
        out.push((name, entry));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn file(data: &[u8]) -> Entry {
        Entry::File { data: data.to_vec(), exec: false }
    }

    fn params() -> ImageParams<'static> {
        ImageParams { uuid: *b"lumen-app-image!", hash_seed: [3; 16], time: 1_765_584_000, label: "app" }
    }

    /// Writes the image, has e2fsck check it and debugfs read files back (dev-only host tools).
    fn fsck(tree: &[(String, Entry)], reads: &[(&str, Vec<u8>)]) {
        let img = build(tree, &params()).unwrap();
        let path = std::env::temp_dir().join(format!("ext4img-{}-{}", std::process::id(), reads.len()));
        std::fs::write(&path, &img).unwrap();
        let p = path.to_str().unwrap();
        let Ok(out) = Command::new("e2fsck").args(["-fn", p]).output() else {
            let _ = std::fs::remove_file(&path);
            eprintln!("e2fsck not installed: image not checked");
            return;
        };
        let log = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "e2fsck:\n{log}");
        for (name, want) in reads {
            let got = Command::new("debugfs").args(["-R", &format!("cat {name}"), p]).output().unwrap();
            assert!(got.stdout == *want, "{name}: {} bytes, want {}", got.stdout.len(), want.len());
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_small_tree_checks_clean_and_reads_back() {
        let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let tree = vec![
            ("manifest".to_string(), file(b"id=org.lumen.hello\n")),
            ("empty".to_string(), file(b"")),
            (
                "bin".to_string(),
                Entry::Dir(vec![(
                    "aarch64".into(),
                    Entry::Dir(vec![("main".into(), Entry::File { data: big.clone(), exec: true })]),
                )]),
            ),
            ("assets".to_string(), Entry::Dir(vec![])),
        ];
        fsck(&tree, &[("/manifest", b"id=org.lumen.hello\n".to_vec()), ("/bin/aarch64/main", big), ("/empty", vec![])]);
        assert_eq!(build(&tree, &params()).unwrap(), build(&tree, &params()).unwrap(), "same tree, same image");
    }

    #[test]
    fn many_entries_span_directory_blocks_and_groups() {
        // 3000 entries: a directory of many blocks; a 130 MiB file: two groups and two extents.
        let mut kids: Vec<(String, Entry)> =
            (0..3000).map(|i| (format!("asset-with-a-longish-name-{i:05}"), file(&[i as u8; 10]))).collect();
        kids.push(("zz-last".into(), file(b"end")));
        let huge = vec![0x5Au8; (130 << 20) + 5];
        let tree = vec![("assets".to_string(), Entry::Dir(kids)), ("huge".to_string(), file(&huge))];
        fsck(
            &tree,
            &[
                ("/assets/zz-last", b"end".to_vec()),
                ("/assets/asset-with-a-longish-name-02999", vec![2999u32 as u8; 10]),
            ],
        );
    }

    #[test]
    fn bad_trees_are_refused() {
        for name in ["", ".", "..", "a/b", "a\0b", &"x".repeat(256), "lost+found"] {
            assert!(build(&[(name.to_string(), file(b"x"))], &params()).is_err(), "{name:?}");
        }
        let twice = vec![("a".to_string(), file(b"1")), ("a".to_string(), file(b"2"))];
        assert!(build(&twice, &params()).is_err());
    }

    fn sample_tree() -> Vec<(String, Entry)> {
        vec![
            ("manifest".to_string(), file(b"id=org.lumen.hello\n")),
            ("empty".to_string(), file(b"")),
            (
                "bin".to_string(),
                Entry::Dir(vec![(
                    "aarch64".into(),
                    Entry::Dir(vec![("main".into(), Entry::File { data: vec![7; 9000], exec: true })]),
                )]),
            ),
            ("assets".to_string(), Entry::Dir(vec![])),
        ]
    }

    #[test]
    fn what_the_writer_makes_is_proven() {
        let img = build(&sample_tree(), &params()).unwrap();
        let p = check(&img[..], img.len() as u64).unwrap();
        assert_eq!((p.files, p.dirs, p.blocks as usize), (3, 4, img.len() / BS));
        // An empty tree, and one whose directory spans blocks and whose file spans extents and groups.
        let none = build(&[], &params()).unwrap();
        assert_eq!(check(&none[..], none.len() as u64).unwrap().files, 0);
        let mut kids: Vec<(String, Entry)> =
            (0..3000).map(|i| (format!("asset-with-a-longish-name-{i:05}"), file(&[i as u8; 10]))).collect();
        kids.push(("big".into(), file(&vec![5u8; 130 << 20])));
        let big = build(&[("d".to_string(), Entry::Dir(kids))], &params()).unwrap();
        assert_eq!(check(&big[..], big.len() as u64).unwrap().files, 3001);
    }

    /// D95's claim, tested whole: change any one byte of the image and either the check refuses it, or the byte
    /// is in a block the kernel's ext4 code never interprets (a file's contents, or a block nothing uses).
    #[test]
    fn no_byte_the_kernel_interprets_can_differ() {
        let img = build(&sample_tree(), &params()).unwrap();
        let (_, layout, file_runs) = check_inner(&img[..], img.len() as u64).unwrap();
        let in_runs = |runs: &[(u32, u32)], b: u32| runs.iter().any(|&(s, l)| b >= s && b < s + l);
        let (mut refused, mut data) = (0u32, 0u32);
        let mut bad = img.clone();
        for at in 0..img.len() {
            let b = (at / BS) as u32;
            let free = in_runs(&file_runs, b) || !in_runs(&layout.used, b);
            // Every byte of every block the kernel interprets; of the others a sample.
            if free && at % 509 != 0 {
                continue;
            }
            bad[at] ^= 0x10;
            match check(&bad[..], bad.len() as u64) {
                Err(_) => refused += 1,
                Ok(_) => {
                    assert!(free, "byte {at} (block {b}) may differ");
                    data += 1;
                }
            }
            bad[at] ^= 0x10;
        }
        assert_eq!(bad, img);
        // 64 blocks: 3 hold file contents (1 + 0 + 3 of main, less the manifest's), the rest is metadata or unused.
        assert!(refused > 8 * BS as u32 && data > 0, "{refused} refused, {data} data");
    }

    #[test]
    fn shapes_the_writer_never_makes_are_refused() {
        let img = build(&sample_tree(), &params()).unwrap();
        let len = img.len() as u64;
        assert!(check(&img[..img.len() - BS], len - BLOCK).is_err(), "a shorter image");
        assert!(check(&img[..], len - 1).is_err(), "not whole blocks");
        assert!(check(&img[..100], len).is_err(), "cut short: an error, not a panic");
        assert!(check(&[][..], 0).is_err());
        let mut longer = img.clone();
        longer.extend_from_slice(&[0u8; BS]);
        assert!(check(&longer[..], len + BLOCK).is_err(), "a block more than the tree needs");
        // A filesystem of the userdata kind (journal, reserved blocks): not an app image.
        let mut disk = Img(vec![0u8; 16 << 20]);
        let p = Params {
            bytes: 16 << 20,
            uuid: [1; 16],
            hash_seed: [2; 16],
            time: 1,
            label: "data",
            reserved_gid: 0,
            zero_inode_tables: true,
        };
        format(&mut disk, &p).unwrap();
        assert!(check(&disk.0[..], 16 << 20).is_err());
        // Noise and all-ones.
        let mut x = 0x2545_F491u32;
        let noise: Vec<u8> = (0..img.len())
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        assert!(check(&noise[..], len).is_err());
        assert!(check(&vec![0xFFu8; img.len()][..], len).is_err());
    }
}
