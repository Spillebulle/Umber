# Installing Umber

The short version is in the [README](../README.md#install). This page has the rest.

## Updates through your package manager

The `.deb`, the `.rpm` and the Arch package add the
[Spillebulle archive](https://spillebulle.github.io/packages/) as they install,
so `apt upgrade`, `pacman -Syu` or your usual system update carries Umber
along with everything else, on CachyOS and the other Arch distributions too.
Nothing to configure.

To add the archive first and install from it, or on a machine that installed
Umber before it enrolled the machine, on Debian, Ubuntu, Mint and Pop!_OS:

```sh
sudo mkdir -p /etc/apt/keyrings
curl -fsSL https://spillebulle.github.io/packages/spillebulle-archive.asc   | sudo gpg --dearmor -o /etc/apt/keyrings/spillebulle-archive.gpg
sudo tee /etc/apt/sources.list.d/spillebulle.sources >/dev/null <<'EOF'
Types: deb
URIs: https://spillebulle.github.io/packages/deb/
Suites: ./
Signed-By: /etc/apt/keyrings/spillebulle-archive.gpg
EOF
sudo apt update && sudo apt install umber
```

On Arch, CachyOS, EndeavourOS and Manjaro:

```sh
curl -fsSL https://spillebulle.github.io/packages/spillebulle-archive.asc -o /tmp/spillebulle-archive.asc
sudo pacman-key --add /tmp/spillebulle-archive.asc
sudo pacman-key --lsign-key 7A9EA69E033F3C3EF4F53EB4A72BC0FD5E061ADA
printf '%s
' 'SigLevel = Required DatabaseRequired'   'Server = https://spillebulle.github.io/packages/arch/$arch'   | sudo tee /etc/pacman.d/spillebulle >/dev/null
printf '
[spillebulle]
Include = /etc/pacman.d/spillebulle
' | sudo tee -a /etc/pacman.conf >/dev/null
sudo pacman -Syu umber-bin
```

On Fedora, RHEL and openSUSE:

```sh
sudo rpm --import https://spillebulle.github.io/packages/spillebulle-archive.asc
sudo tee /etc/yum.repos.d/spillebulle.repo >/dev/null <<'EOF'
[spillebulle]
name=Spillebulle
baseurl=https://spillebulle.github.io/packages/rpm/
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=https://spillebulle.github.io/packages/spillebulle-archive.asc
EOF
```

## Other files on the release page

The [release page](https://github.com/Spillebulle/umber/releases/latest) also
has a Windows `.msi` for deploying to many machines, a Windows `.zip` with no
installer, a Linux `.tar.gz` with no package, and a Flatpak bundle.

## Android

Open the `.apk` on the tablet. Android asks once whether your browser may
install apps, and once more when Umber installs its first update. The interface
is the desktop one, so it wants a tablet rather than a phone.

## What the machine needs

A GPU with Vulkan, Direct3D 12 or Metal, which is essentially any machine from
the last decade. The Linux packages pull in the libraries Umber opens at
runtime, so your package manager handles the rest.

## Updates inside Umber

Umber checks for new versions when it starts and shows you the release notes
before anything is downloaded. You can turn that off on the first run, or in
**Settings, General**.

## Building from source

```sh
cargo run --release
```

You need Rust 1.92 or newer. [`architecture.md`](architecture.md) has the
platform prerequisites, how the stroke pipeline works and why it is built that
way. `CLAUDE.md` has every invariant that has to hold.
