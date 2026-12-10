---
title: Install Lantern Design
description: Download Lantern Design 0.7.1 for Windows 11, macOS or Linux, or install it from Lantern.
order: 20
verified: 0.7.1
---

Download the file for your system from the [latest release](https://github.com/Bluetwinklez/lantern-design/releases/latest) and install it. In the file names, `<version>` stands for the version number, for example `0.7.1`. The release also has `SHA256SUMS.txt`, which lists a checksum for every file. The [Lantern Design page on github.com/Bluetwinklez/lantern](https://github.com/Bluetwinklez/lantern-design) links to the download as well.

## Windows 11

1. Open the [latest release](https://github.com/Bluetwinklez/lantern-design/releases/latest).
2. Download `lantern-design-<version>-windows-x64.msi`. It fits most PCs (64-bit Intel and AMD).
3. Run the file and follow the installer.
4. Start **Lantern Design** from the Start menu.

The release also has an `arm64` installer for ARM PCs such as Snapdragon, and a 32-bit `x86` installer. To run without installing, download `lantern-design-<version>-windows-x64-portable.zip` (or the `arm64` or `x86` version), unzip it and start the program inside. The installers and executables are code-signed.

## macOS

1. Download `lantern-design-<version>-macos-universal.dmg`. It works on Apple silicon and Intel Macs.
2. Open it and drag Lantern Design to Applications.

The app is signed and notarized.

## Linux

Pick one file from the release. Replace `x86_64` with `aarch64` on ARM.

| File                                          | Notes                                                    |
|-----------------------------------------------|----------------------------------------------------------|
| `lantern-design-<version>-linux-x86_64.AppImage` | Runs anywhere.                                           |
| `lantern-design-<version>-linux-x86_64.flatpak`  | Sandboxed. Install with `flatpak install --user <file>`. |
| `lantern-design-<version>-linux-x86_64.deb`      | Debian and Ubuntu.                                       |
| `lantern-design-<version>-linux-x86_64.rpm`      | Fedora, RHEL and openSUSE.                               |
| `lantern-design-<version>-linux-x86_64.tar.gz`   | Unpack anywhere.                                         |

For RISC-V there is a `.deb`, an `.rpm` and a tarball, named with `riscv64` in place of `x86_64`. There is no AppImage or Flatpak for RISC-V. The RISC-V build needs glibc 2.39 or newer (Ubuntu 24.04 or newer). A FreeBSD build (`lantern-design-<version>-freebsd-x86_64.tar.gz`) is on the release page too.

## Install with Lantern

Lantern lists Lantern Design and can install and update it for you. See [Lantern](https://github.com/Bluetwinklez/lantern) for how it works.

## First run

Open Lantern Design. You land on the start screen. Continue with [Getting started](index.md). If the window closes right away, see [Lantern Design closes right after it starts](../troubleshooting/app-closes-at-start.md).
