#!/usr/bin/env python3
"""Dev tool (D91, D99, D113): a corpus phone folder from LineageOS's own repositories, for phones we do not have.

  lineage-fetch.py <wiki dir> <corpus dir> list            the maintained devices: codename, chip, branch
  lineage-fetch.py <wiki dir> <corpus dir> <codename>...   fetch these (folder lineage-<codename>)

Sources: the device's tree (github.com/LineageOS/android_device_*) and the trees it depends on
(lineage.dependencies) for start scripts, device rules, storage tables and HAL lists; the maker's files Lineage
tracks for it (github.com/TheMuppets/proprietary_vendor_*) for the vendor's own scripts and HAL programs.
The result is the files as a source tree names them, placed where the phone would have them by rule of
thumb: it is not an installed vendor image, and the folder's phone.txt says so. Only what the readers read is
fetched (git partial clone); nothing is run.
"""
import json, os, re, shutil, subprocess, sys, glob, time

GH = "https://github.com"
KEEP = ["*.rc", "fstab*", "*manifest*.xml", "*compatibility_matrix*.xml", "/proprietary/**/bin/hw/*",
        "/proprietary/**/etc/passwd", "/proprietary/**/etc/group", "*.prop", "lineage.dependencies", "config.fs"]


def devices(wiki):
    out = {}
    for f in sorted(glob.glob(os.path.join(wiki, "_data/devices/*.yml"))):
        t = open(f, errors="replace").read()
        g = lambda k: (re.search(r"^%s:\s*(.+)$" % k, t, re.M) or [None, ""])[1].strip().strip("'\"")
        m = re.search(r"^maintainers:\s*\[(.*?)\]", t, re.M)
        if not (m and m.group(1).strip()):
            continue
        out[g("codename")] = dict(code=g("codename"), oem=g("vendor"), name=g("name"), soc=g("soc"),
                                  branch="lineage-" + g("current_branch"), tree=g("tree"))
    return out


def git(*a, cwd=None):
    return subprocess.run(["git", *a], cwd=cwd, capture_output=True, text=True, timeout=900)


def clone(repo, branch, to):
    """Only the files of KEEP, at `branch`. False when the repository or branch is not there."""
    if os.path.isdir(to):
        return True
    env_url = f"{GH}/{repo}"
    for wait in (0, 30, 120):
        # The host turns away many clones in a row for a while: that is not "no such repository".
        time.sleep(wait)
        r = git("clone", "-q", "--depth", "1", "--filter=blob:none", "--no-checkout", "-b", branch, env_url, to)
        if r.returncode == 0:
            break
        shutil.rmtree(to, ignore_errors=True)
        if "not found" in r.stderr.lower() or "could not find remote branch" in r.stderr.lower():
            return False
    else:
        return False
    git("sparse-checkout", "set", "--no-cone", *KEEP, cwd=to)
    r = git("checkout", "-q", branch, cwd=to)
    return r.returncode == 0


def place_tree(src, root, tag):
    """A device tree's files, where its makefiles usually install them."""
    n = 0
    for dp, _, fs in os.walk(src):
        if "/.git" in dp or dp.endswith(".git"):
            continue
        for f in fs:
            p = os.path.join(dp, f)
            rel = os.path.relpath(p, src)
            if rel.startswith("proprietary/") or "/recovery/" in "/" + rel or "recovery" in f:
                continue
            if f.startswith("ueventd") and f.endswith(".rc"):
                to, mode = "vendor/ueventd.rc", "a"
            elif f.endswith(".rc"):
                to, mode = ("vendor/etc/init/hw/" if f.startswith("init.") and "/rootdir/" in "/" + rel else "vendor/etc/init/") + f, "w"
            elif f.startswith("fstab"):
                to, mode = "vendor/etc/" + f, "w"
            elif "manifest" in f and f.endswith(".xml") and "compatibility" not in f and "framework" not in rel:
                to, mode = f"vendor/etc/vintf/manifest/{tag}-{f}", "w"
            else:
                continue
            dst = os.path.join(root, to)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            with open(dst, mode + "b") as o:
                o.write(open(p, "rb").read())
                o.write(b"\n")
            n += 1
    return n


def place_blobs(src, root):
    n = 0
    base = os.path.join(src, "proprietary")
    for dp, _, fs in os.walk(base):
        for f in fs:
            rel = os.path.relpath(os.path.join(dp, f), base)
            if not rel.startswith(("vendor/", "odm/")):
                continue
            dst = os.path.join(root, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            shutil.copyfile(os.path.join(dp, f), dst)
            n += 1
    return n


def fetch(d, corpus, work):
    dir = os.path.join(corpus, "lineage-" + d["code"])
    root = os.path.join(dir, "root")
    if os.path.exists(os.path.join(dir, "phone.txt")):
        return "have"
    shutil.rmtree(dir, ignore_errors=True)
    todo, seen, trees, blobs, missing = [d["tree"]], set(), 0, 0, []
    while todo:
        repo = todo.pop(0)
        if repo in seen or not repo.startswith("android_device_"):
            continue
        seen.add(repo)
        at = os.path.join(work, repo + "@" + d["branch"])
        if not clone("LineageOS/" + repo, d["branch"], at):
            missing.append(repo)
            continue
        trees += place_tree(at, root, repo.removeprefix("android_device_"))
        try:
            deps = json.load(open(os.path.join(at, "lineage.dependencies")))
            todo += [x.get("repository", "") for x in deps if isinstance(x, dict)]
        except (OSError, ValueError):
            pass
        v = "proprietary_vendor_" + repo.removeprefix("android_device_")
        vat = os.path.join(work, v + "@" + d["branch"])
        if clone("TheMuppets/" + v, d["branch"], vat):
            blobs += place_blobs(vat, root)
        else:
            missing.append(v)
    if trees == 0:
        shutil.rmtree(dir, ignore_errors=True)
        return "no tree: " + " ".join(missing)
    os.makedirs(dir, exist_ok=True)
    # The hardware name the vendor's files are named by: an init.<name>.rc that has an fstab.<name> beside it.
    rcs = {f[5:-3] for f in os.listdir(os.path.join(root, "vendor/etc/init/hw")) if f.startswith("init.")} if os.path.isdir(os.path.join(root, "vendor/etc/init/hw")) else set()
    tabs = [f[6:] for f in sorted(os.listdir(os.path.join(root, "vendor/etc"))) if f.startswith("fstab.")]
    hw = next((t for t in tabs if t in rcs), next((t for t in tabs if t not in ("efs", "modem", "persist", "postinstall", "ramplus", "enableswap", "emmc")), ""))
    with open(os.path.join(dir, "phone.txt"), "w") as o:
        if hw:
            o.write(f"hardware={hw}\n")
        o.write(f"name={d['oem']} {d['name']} ({d['code']})\nsoc={d['soc']}\nandroid={d['branch']}\n"
                f"source=LineageOS device trees + the maker's files Lineage tracks; a source tree placed by rule of "
                f"thumb, not an installed vendor image\n")
    return f"{trees} tree files, {blobs} maker's files" + (f"; not found: {' '.join(missing)}" if missing else "")


def main():
    wiki, corpus, *what = sys.argv[1:]
    devs = devices(wiki)
    if what == ["list"]:
        for d in devs.values():
            print(f"{d['code']}\t{d['branch']}\t{d['soc']}")
        return
    work = os.path.join(corpus, ".lineage-work")
    os.makedirs(work, exist_ok=True)
    for c in what:
        d = devs.get(c)
        print(f"{c}: {fetch(d, corpus, work) if d else 'not a maintained Lineage device'}", flush=True)


main()
