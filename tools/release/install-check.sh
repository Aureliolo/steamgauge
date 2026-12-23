#!/usr/bin/env bash
# Installs what package.sh made the way a person would, then runs the installed program: it has
# to name the version it was built as, and its window has to stay up. A package that installs and
# then fails to start passes every other check in the release. Each installer also has to say
# who makes it, under which name and licence, exactly as written below, and on Windows and Linux
# it has to replace a copy of 0.1.2, which was packaged and published under other names.
#
#   tools/release/install-check.sh <target> <version> <dir>
#
# The Linux run lints the .deb with lintian in a Debian container ($DEBIAN_IMAGE) and installs it
# on this machine, and lints and installs the .rpm in a Fedora container ($FEDORA_IMAGE, by
# install-check-fedora.sh), so both package formats are linted and installed by their own tools.

# A command whose output is compared is checked by the comparison: if it fails, what it printed
# is not what was expected.
# shellcheck disable=SC2312
# shellcheck disable=SC2311 # macOS bash 3.2 has no inherit_errexit, so the substitutions cannot opt in.
set -euo pipefail

target="$1"
version="$2"
dir="$3"

VERSION="${version}"
# shellcheck source=tools/release/names.sh
source "$(dirname "${BASH_SOURCE[0]}")/names.sh"
listed="$(installers "${target}")"
read -r -a installer_names <<< "${listed}"

maintainer="Aurelio Amoroso <19254254+Aureliolo@users.noreply.github.com>"
publisher="Aurelio Amoroso"
copyright="Copyright (c) 2026 Aurelio Amoroso"
homepage="https://github.com/Aureliolo/steamgauge"

# The last release whose packages are named steam-gauge and whose Windows setup registers the
# publisher "Aurelio", by the digests in its signed SHA256SUMS.
previous=0.1.2
previous_url="${homepage}/releases/download/v${previous}"
previous_setup="steamgauge-${previous}-windows-x64-setup.exe"
previous_setup_sha256=63f0551f6fc2945d9e47cab7dfa3016314996ed21d21af4dd2c77aae0cc4c44b
previous_deb="steamgauge_${previous}_amd64.deb"
previous_deb_sha256=d204b1aebbbe1fd42f5ad2dae442281a44237569dd9870c03144856ffc85ae97
previous_rpm="steamgauge-${previous}-1.x86_64.rpm"
previous_rpm_sha256=21a4b3c90475a294349e56002fe0628db1d34d0021fd5baaec12dc7fa5152bb3

fetch_previous() {
  curl -fsSL --proto '=https' --tlsv1.2 --retry 6 --retry-all-errors -o "$3/$1" "${previous_url}/$1"
  echo "$2  $3/$1" | sha256sum --check --strict
}

sorted_words() {
  printf '%s\n' "$@" | LC_ALL=C sort | tr '\n' ' '
}

same() {
  if [[ "$2" != "$3" ]]; then
    echo "$1 is '$2', not '$3'." >&2
    exit 1
  fi
  echo "$1: $2"
}

# Each step says what it is about to do and has four minutes to do it, so a step that waits on
# something no one will ever answer fails as itself rather than as the job's timeout. A Windows
# setup program that waits does so on a window nobody can see on this machine, so what is open
# then, and which process holds it, is printed before giving up.
step() {
  local what="$1"
  shift
  echo "::group::${what}"
  "$@" &
  local pid=$!
  local waited=0
  while kill -0 "${pid}" 2>/dev/null && [[ "${waited}" -lt 240 ]]; do
    sleep 2
    waited=$((waited + 2))
  done
  if kill -0 "${pid}" 2>/dev/null; then
    echo "${what}: still running after four minutes." >&2
    if command -v powershell > /dev/null; then
      powershell -NoProfile -Command \
        "Get-Process | Where-Object MainWindowTitle | Format-Table Id, ProcessName, MainWindowTitle -AutoSize | Out-String -Width 300; Get-CimInstance Win32_Process | Where-Object { \$_.CreationDate -gt (Get-Date).AddMinutes(-6) } | Format-Table ProcessId, ParentProcessId, Name, CommandLine -AutoSize | Out-String -Width 400" >&2
    fi
    exit 1
  fi
  wait "${pid}"
  echo "::endgroup::"
}

expect_version() {
  local said answer
  answer="$(mktemp)"
  step "Asking $1 for its version" bash -c '"$@" --version > "'"${answer}"'"' _ "$@"
  said="$(cat "${answer}")"
  if [[ "${said}" != "steamgauge ${version}" ]]; then
    echo "$* --version said '${said}', not 'steamgauge ${version}'." >&2
    exit 1
  fi
  echo "${said}"
}

# The window is the program most people run, and a missing library or a broken asset shows up
# only when it starts. Up for a while and not exited is as much as a machine with no one at it
# can tell.
stays_up() {
  echo "Starting the window: $*"
  "$@" &
  local pid=$!
  sleep 20
  if ! kill -0 "${pid}" 2>/dev/null; then
    wait "${pid}" || true
    echo "The window exited within 20 seconds of starting." >&2
    exit 1
  fi
  # On Windows the window is ended with its whole tree, the WebView2 processes it started included,
  # which a signal to the program alone leaves running.
  if [[ -r "/proc/${pid}/winpid" ]]; then
    taskkill //F //T //PID "$(cat "/proc/${pid}/winpid")" > /dev/null 2>&1 || true
  fi
  kill "${pid}" 2>/dev/null || true
  sleep 2
  kill -9 "${pid}" 2>/dev/null || true
  wait "${pid}" 2>/dev/null || true
  echo "The window stayed up."
}

# One value PowerShell reads, without the carriage return it ends its output with.
powershell_value() {
  local said
  said="$(powershell -NoProfile -Command "$1")"
  printf '%s' "${said%$'\r'}"
}

# Every process holding a file, by the Restart Manager the setup program asks before it closes
# whatever holds the installed program.
holders() {
  powershell -NoProfile -File "$(cygpath -w tools/release/file-holders.ps1)" -File "$(cygpath -w "$1")" | tr -d '\r'
}

# taskkill returns once it has asked, and a program it ends holds its file until Windows has torn
# the process down, which the next write to that file can lose the race to.
all_ended() {
  local waited=0
  while grep -qi "$1" <(tasklist //FI "IMAGENAME eq $1" //NH); do
    if [[ "${waited}" -ge 30 ]]; then
      echo "A $1 is still running 30 seconds after it was ended." >&2
      exit 1
    fi
    sleep 1
    waited=$((waited + 1))
  done
}

# The details Windows shows for a program under Properties, from its version resource.
version_details() {
  local file pair
  file="$(cygpath -w "$1")"
  shift
  for pair in "$@"; do
    same "$(basename "${file}")'s ${pair%%=*}" \
      "$(powershell_value "(Get-Item -LiteralPath '${file}').VersionInfo.${pair%%=*}")" "${pair#*=}"
  done
}

case "${target}" in
  x86_64-pc-windows-msvc)
    setup="${dir}/${installer_names[0]}"
    home="$(cygpath -u "${LOCALAPPDATA:?}")/SteamGauge"
    folder="$(cygpath -w "${home}")"
    version_details "${setup}" "ProductName=SteamGauge" "LegalCopyright=${copyright}"
    # `//S` reaches the setup program as `/S`: Git Bash takes a lone `/S` for a path and hands the
    # program `S:/`, which it does not know, so it opens its wizard and waits on it.
    previous_dir="$(mktemp -d)"
    fetch_previous "${previous_setup}" "${previous_setup_sha256}" "${previous_dir}"
    step "Installing ${previous} silently" "${previous_dir}/${previous_setup}" //S
    same "The folder ${previous} keeps under Software\\Aurelio" \
      "$(powershell_value "(Get-Item 'HKCU:\\Software\\Aurelio\\SteamGauge').GetValue('')")" "${folder}"
    # A person upgrading opens the setup program's window. Its welcome page's button installs, over
    # the older copy where it is: Tauri's own script would ask next whether to uninstall first, by
    # default yes, which runs the old uninstaller and its offer to delete the library, and then
    # where to install, which the older copy's entry already says.
    echo "::group::Upgrading ${previous} through the setup program's window"
    upgrade="$(powershell -NoProfile -File "$(cygpath -w tools/release/setup-window-upgrade.ps1)" -Setup "$(cygpath -w "${setup}")" | tr -d '\r')"
    echo "${upgrade}"
    echo "::endgroup::"
    if ! grep -qx "Welcome button: Install" <<<"${upgrade}"; then
      echo "The setup program's welcome page over ${previous} does not offer to install." >&2
      exit 1
    fi
    after_welcome="$(sed -n '/^--- Pressing Install$/,/^--- /p' <<<"${upgrade}")"
    if ! grep -qE "^(Installing|Installation Complete)$" <<<"${after_welcome}"; then
      echo "Pressing Install on the welcome page over ${previous} does not start installing." >&2
      exit 1
    fi
    if grep -q "Choose Install Location" <<<"${upgrade}"; then
      echo "Upgrading ${previous} through the setup program's window asks where to install." >&2
      exit 1
    fi
    expect_version "${home}/steamgauge.exe"
    step "Installing silently over it" "${setup}" //S
    ls -la "${home}"
    for file in steamgauge.exe DirectML.dll msvcp140.dll vcruntime140.dll LICENSE THIRD-PARTY-NOTICES.txt; do
      test -f "${home}/${file}" || { echo "The installer put no ${file} in ${home}." >&2; exit 1; }
    done
    version_details "${home}/steamgauge.exe" "CompanyName=${publisher}" "FileDescription=SteamGauge" \
      "InternalName=steamgauge" "LegalCopyright=${copyright}" "OriginalFilename=steamgauge.exe" \
      "ProductName=SteamGauge" "ProductVersion=${version}"
    # A windowed program writes to a pipe it is given, which is what the command substitution
    # gives it.
    expect_version "${home}/steamgauge.exe"
    stays_up "${home}/steamgauge.exe"
    taskkill //F //IM steamgauge.exe > /dev/null 2>&1 || true
    all_ended steamgauge.exe
    # What Apps and winget know the installed copy by, and the folder the next setup program
    # replaces it from, kept under the publisher's name with nothing left under 0.1.2's.
    entry='HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\SteamGauge'
    same "The entry in Apps' DisplayName" "$(powershell_value "(Get-ItemProperty '${entry}').DisplayName")" SteamGauge
    same "The entry in Apps' Publisher" "$(powershell_value "(Get-ItemProperty '${entry}').Publisher")" "${publisher}"
    same "The folder kept under Software\\${publisher}" \
      "$(powershell_value "(Get-Item 'HKCU:\\Software\\${publisher}\\SteamGauge').GetValue('')")" "${folder}"
    same "Whether Software\\Aurelio\\SteamGauge is left" \
      "$(powershell_value "Test-Path 'HKCU:\\Software\\Aurelio\\SteamGauge'")" False
    program="${home}/steamgauge.exe"
    shipped="$(sha256sum "${program}" | cut -d' ' -f1)"
    # Where each steamgauge.exe running now was started from, the window's or the assistants'
    # `steamgauge mcp`, joined by semicolons.
    started_from() {
      local which=notlike
      [[ "$1" == assistants ]] && which=like
      powershell_value "(@(Get-CimInstance Win32_Process -Filter \"Name='steamgauge.exe'\" | Where-Object { \$_.CommandLine -${which} '* mcp' }) | ForEach-Object { \$_.ExecutablePath }) -join ';'"
    }
    there() {
      if [[ -e "$1" ]]; then echo yes; else echo no; fi
    }
    # An assistant's own `steamgauge mcp`, its input held open as the assistant holds it.
    assistant() {
      sleep 600 | "${program}" mcp > /dev/null 2>&1 &
      sleep 5
    }
    # Each assistant runs its own `steamgauge mcp` from the installed program for as long as the
    # assistant runs. An install closes the window alone, and moves the program the assistant's
    # copy still runs aside, into a folder of its own under replaced; the next install removes the
    # folder once nothing holds it.
    "${program}" > /dev/null 2>&1 &
    assistant
    sleep 15
    same "Where the window runs from" "$(started_from window)" "${folder}\\steamgauge.exe"
    same "Where an assistant's copy runs from" "$(started_from assistants)" "${folder}\\steamgauge.exe"
    step "Installing silently with the window and an assistant's copy running" "${setup}" //S
    same "Where a window runs from after installing" "$(started_from window)" ""
    # Windows keeps the path a process was started from, so where the copy runs from now is told
    # by what holds the program moved aside.
    moved=("${home}"/replaced/*/steamgauge.exe)
    if [[ "${#moved[@]}" -ne 1 || ! -f "${moved[0]}" || ! -f "$(dirname "${moved[0]}")/DirectML.dll" ||
      ! -f "$(dirname "${moved[0]}")/msvcp140.dll" ]]; then
      echo "Installing did not move the program and the DLLs it holds aside into one folder under replaced." >&2
      ls -laR "${home}" >&2
      exit 1
    fi
    held_by="$(holders "${moved[0]}")"
    echo "${held_by}"
    if ! grep -q " mcp" <<<"${held_by}"; then
      echo "No assistant's copy runs from ${moved[0]} after installing." >&2
      exit 1
    fi
    echo "The assistant's copy runs on from ${moved[0]}."
    same "The program installed beside it" "$(sha256sum "${program}" | cut -d' ' -f1)" "${shipped}"
    expect_version "${program}"
    taskkill //F //IM steamgauge.exe > /dev/null 2>&1 || true
    all_ended steamgauge.exe
    step "Installing silently once nothing holds what was moved aside" "${setup}" //S
    same "Whether what was moved aside is left" "$(there "${home}/replaced")" no
    # A setup program run over an install whose program can be neither written nor moved for a
    # while, as when a scanner reads a program just written. Held briefly, the setup waits and
    # replaces it; past the setup's minute of patience, it stops with an error and copies nothing,
    # rather than leaving new libraries beside the old program. A PowerShell that holds the program
    # open, sharing it for reading alone, stands in for the scanner. The installed program is
    # marked first, so whether it was replaced can be told from its bytes. The stand-in says when
    # it holds the file by writing a file of its own: a DLL a running program has loaded cannot
    # be written before it is held either, so trying to write tells nothing.
    hold() {
      local file="$1" held waited=0
      held="$(mktemp -u)"
      powershell -NoProfile -Command "\$ErrorActionPreference = 'Stop'; \$held = [IO.File]::Open('$(cygpath -w "${file}")', 'Open', 'Read', 'Read'); Set-Content '$(cygpath -w "${held}")' held; Start-Sleep $2; \$held.Close()" &
      holder=$!
      until [[ -e "${held}" ]]; do
        if [[ "${waited}" -ge 30 ]]; then
          echo "The stand-in for a scanner did not hold ${file} within 30 seconds." >&2
          exit 1
        fi
        sleep 1
        waited=$((waited + 1))
      done
      rm -f "${held}"
    }
    # Nothing but the stand-in may hold the program, so a write refused here is not the setup's to
    # answer for. Either way, what held it is named.
    # Windows can keep a program busy for a moment after its last process ends, with no holder left.
    mark() {
      local waited=0
      holders "${program}"
      until printf 'marked' >> "${program}"; do
        if [[ "${waited}" -ge 30 ]]; then
          echo "The installed program could not be marked within 30 seconds." >&2
          holders "${program}" >&2
          exit 1
        fi
        sleep 1
        waited=$((waited + 1))
      done
    }
    mark
    hold "${program}" 10
    step "Installing silently over a program unwritable for ten seconds" "${setup}" //S
    wait "${holder}"
    if [[ "$(sha256sum "${program}" | cut -d' ' -f1)" != "${shipped}" ]]; then
      echo "The setup program left the program it could not write at once unreplaced." >&2
      exit 1
    fi
    echo "The setup program waited for the program to be writable and replaced it."
    mark
    marked="$(sha256sum "${program}" | cut -d' ' -f1)"
    hold "${program}" 90
    echo "::group::Installing silently over a program unwritable past the setup's patience"
    refused=0
    "${setup}" //S || refused=$?
    echo "::endgroup::"
    wait "${holder}"
    if [[ "${refused}" -eq 0 ]]; then
      echo "The setup program reported success over a program it could not replace." >&2
      exit 1
    fi
    if [[ "$(sha256sum "${program}" | cut -d' ' -f1)" != "${marked}" ]]; then
      echo "The setup program changed the program it was refused, leaving a mixed install." >&2
      exit 1
    fi
    echo "The setup program stopped with exit code ${refused} and left the install as it was."
    step "Installing silently once nothing holds the program" "${setup}" //S
    if [[ "$(sha256sum "${program}" | cut -d' ' -f1)" != "${shipped}" ]]; then
      echo "The setup program did not replace the program once it was free." >&2
      exit 1
    fi
    # The uninstall a quiet uninstaller such as winget runs is the one the setup program
    # registered, so that is the one checked, and then run, with an assistant still running a
    # copy an install moved aside, which uninstalling closes and removes too. The uninstaller asks
    # Windows what holds each program and waits for that to end, but not what holds the DLLs
    # beside it. So a stand-in holds the installed DLL for ten seconds and a DLL moved aside for
    # twenty, as a scanner would or a copy just ended that Windows has not torn down yet. The
    # uninstaller removes the installed files first and what was moved aside last, so it has to
    # wait for the one and then still for the other to remove the folder.
    same "The quiet uninstall the setup program registered" \
      "$(powershell_value "(Get-ItemProperty '${entry}').QuietUninstallString")" "\"${folder}\\uninstall.exe\" /S"
    assistant
    step "Installing silently with an assistant's copy running" "${setup}" //S
    moved=("${home}"/replaced/*/DirectML.dll)
    test -f "${moved[0]}" || { echo "Installing moved nothing aside from the assistant's copy." >&2; exit 1; }
    hold "${home}/DirectML.dll" 10
    holding_installed="${holder}"
    hold "${moved[0]}" 20
    step "Uninstalling silently with two DLLs held" "${home}/uninstall.exe" //S
    # NSIS's uninstaller copies itself to %TEMP% and carries on from there, so it returns before
    # the files are gone; and it removes the files before the entry in Apps, so both are waited
    # for, or the entry is read in the moment between them.
    for _ in $(seq 60); do
      listed="$(powershell_value "Test-Path '${entry}'")"
      [[ -e "${home}" || "${listed}" != False ]] || break
      sleep 2
    done
    wait "${holding_installed}" "${holder}"
    same "What runs from ${folder} after uninstalling" "$(started_from assistants)$(started_from window)" ""
    # The input each assistant's copy was given, which outlives the copy.
    jobs -p | xargs -r kill 2>/dev/null || true
    if [[ -e "${home}/steamgauge.exe" ]]; then
      echo "Uninstalling left ${home}/steamgauge.exe behind." >&2
      ls -laR "${home}" >&2
      exit 1
    fi
    if [[ -e "${home}" ]]; then
      echo "Uninstalling left ${home} behind." >&2
      ls -laR "${home}" >&2
      exit 1
    fi
    same "Whether uninstalling left its entry in Apps" "$(powershell_value "Test-Path '${entry}'")" False
    ;;
  aarch64-apple-darwin)
    mount="$(mktemp -d)"
    hdiutil attach -nobrowse -readonly -mountpoint "${mount}" "${dir}/${installer_names[0]}"
    mkdir -p "${HOME}/Applications"
    cp -R "${mount}/SteamGauge.app" "${HOME}/Applications/"
    hdiutil detach "${mount}"
    app="${HOME}/Applications/SteamGauge.app"
    for file in LICENSE THIRD-PARTY-NOTICES.txt; do
      test -f "${app}/Contents/Resources/${file}" || { echo "The app carries no ${file}." >&2; exit 1; }
    done
    for pair in "CFBundleName=SteamGauge" "CFBundleIdentifier=com.aureliolo.steamgauge" \
      "CFBundleShortVersionString=${version}" "NSHumanReadableCopyright=${copyright}"; do
      same "The app's ${pair%%=*}" \
        "$(/usr/libexec/PlistBuddy -c "Print :${pair%%=*}" "${app}/Contents/Info.plist")" "${pair#*=}"
    done
    # Sealed ad hoc: no identity, but every file of the bundle is what the build wrote.
    codesign --verify --deep --strict "${app}"
    expect_version "${app}/Contents/MacOS/steamgauge"
    stays_up "${app}/Contents/MacOS/steamgauge"

    # The app's own update unpacks this tarball in place of the bundle it runs from, so it holds
    # that bundle alone, the disk image's byte for byte.
    unpacked="$(mktemp -d)"
    tar -xzf "${dir}/${installer_names[1]}" -C "${unpacked}"
    same "What the update's tarball holds" "$(ls -A "${unpacked}")" SteamGauge.app
    diff -r "${unpacked}/SteamGauge.app" "${app}" \
      || { echo "The update's tarball holds another app than the disk image." >&2; exit 1; }
    expect_version "${unpacked}/SteamGauge.app/Contents/MacOS/steamgauge"
    ;;
  x86_64-unknown-linux-gnu)
    # What both packages install, each adding its own: Debian's copyright file, changelog and
    # lintian's notes, and the RPM's licence where Fedora keeps licences.
    linux_files=(/usr/bin/steamgauge /usr/share/applications/steamgauge.desktop
      /usr/share/doc/steamgauge/README.md /usr/share/doc/steamgauge/THIRD-PARTY-NOTICES.txt
      /usr/share/icons/hicolor/{32x32,128x128,256x256,512x512}/apps/steamgauge.png
      /usr/share/man/man1/steamgauge.1.gz)
    deb="${dir}/${installer_names[0]}"
    dpkg-deb --info "${deb}"
    for pair in "Package=steamgauge" "Version=${version}-1" "Architecture=amd64" \
      "Maintainer=${maintainer}" "Homepage=${homepage}" "Section=utils" "Priority=optional" \
      "Provides=steam-gauge" "Conflicts=steam-gauge" "Replaces=steam-gauge" \
      "Description=Finds out what players of a game think, from every Steam review"; do
      same "The .deb's ${pair%%=*}" "$(dpkg-deb --field "${deb}" "${pair%%=*}" | head -n 1)" "${pair#*=}"
    done
    depends="$(dpkg-deb --field "${deb}" Depends)"
    [[ "${depends}" =~ ^libc6\ \(\>=\ 2\.[0-9]+\),\ libwebkit2gtk-4\.1-0,\ libgtk-3-0$ ]] \
      || { echo "The .deb depends on '${depends}', not the C library, WebKitGTK 4.1 and GTK 3." >&2; exit 1; }
    echo "The .deb's Depends: ${depends}"
    same "The .deb's files" \
      "$(dpkg-deb --contents "${deb}" | awk '$1 ~ /^-/ { print $NF }' | sed 's|^\./|/|; s|^\([^/]\)|/\1|' | LC_ALL=C sort | tr '\n' ' ')" \
      "$(sorted_words "${linux_files[@]}" /usr/share/doc/steamgauge/changelog.Debian.gz \
        /usr/share/doc/steamgauge/copyright /usr/share/lintian/overrides/steamgauge)"
    # Read from the package rather than the system, which may be set to leave documentation out.
    unpacked="$(mktemp -d)"
    dpkg-deb --extract "${deb}" "${unpacked}"
    doc="${unpacked}/usr/share/doc/steamgauge"
    same "The .deb's copyright file's format" "$(head -n 1 "${doc}/copyright")" \
      "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/"
    grep -qxF "Copyright: 2026 Aurelio Amoroso" "${doc}/copyright" \
      || { echo "The .deb's copyright file does not name Aurelio Amoroso as the holder." >&2; exit 1; }
    grep -qxF "License: Apache-2.0" "${doc}/copyright" \
      || { echo "The .deb's copyright file does not give the licence as Apache-2.0." >&2; exit 1; }
    changelog="$(gzip -dc "${doc}/changelog.Debian.gz")"
    same "The .deb's changelog's entry" "$(head -n 1 <<< "${changelog}")" \
      "steamgauge (${version}-1) unstable; urgency=medium"
    [[ "$(tail -n 1 <<< "${changelog}")" == " -- ${maintainer}  "* ]] \
      || { echo "The .deb's changelog is not signed by ${maintainer}." >&2; exit 1; }
    grep -qxF "Name=SteamGauge" "${unpacked}/usr/share/applications/steamgauge.desktop" \
      || { echo "The .deb's menu entry does not call the program SteamGauge." >&2; exit 1; }

    # Debian's own linter, at Debian's current release, where a warning fails as an error does.
    docker run --rm --volume "${PWD}/${dir}:/packages:ro" "${DEBIAN_IMAGE:?}" bash -euo pipefail -c '
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -qq
      apt-get install --yes --no-install-recommends lintian > /dev/null
      lintian --version
      lintian --fail-on error,warning --display-info "/packages/$1"
    ' _ "${installer_names[0]}"

    previous_dir="$(mktemp -d)"
    fetch_previous "${previous_deb}" "${previous_deb_sha256}" "${previous_dir}"
    sudo apt-get install -y "${previous_dir}/${previous_deb}"
    # shellcheck disable=SC2016 # dpkg-query's own field syntax, not the shell's.
    same "The status of ${previous}'s package" "$(dpkg-query --show --showformat='${db:Status-Status}' steam-gauge)" installed
    sudo apt-get install -y "./${deb}"
    # shellcheck disable=SC2016 # dpkg-query's own field syntax, not the shell's.
    if [[ "$(dpkg-query --show --showformat='${db:Status-Status}' steam-gauge 2>/dev/null || true)" == installed ]]; then
      echo "Installing steamgauge left ${previous}'s steam-gauge installed beside it." >&2
      exit 1
    fi
    sudo dpkg --verify steamgauge
    expect_version /usr/bin/steamgauge
    stays_up xvfb-run --auto-servernum /usr/bin/steamgauge
    # Stopping xvfb-run leaves the program it started running.
    pkill -x steamgauge || true
    sudo apt-get remove -y steamgauge
    if [[ -e /usr/bin/steamgauge ]]; then
      echo "Removing steamgauge left /usr/bin/steamgauge behind." >&2
      exit 1
    fi

    fetch_previous "${previous_rpm}" "${previous_rpm_sha256}" "${previous_dir}"
    here="$(realpath "$(dirname "${BASH_SOURCE[0]}")")"
    docker run --rm --volume "${PWD}/${dir}:/packages:ro" --volume "${previous_dir}:/previous:ro" \
      --volume "${here}/install-check-fedora.sh:/install-check-fedora.sh:ro" \
      --volume "${here}/linux/rpmlint.toml:/rpmlint.toml:ro" \
      --env VERSION="${version}" --env RPM="/packages/${installer_names[1]}" \
      --env PREVIOUS="${previous}" --env PREVIOUS_RPM="/previous/${previous_rpm}" \
      --env HOMEPAGE="${homepage}" --env MAINTAINER="${maintainer}" --env VENDOR="${publisher}" \
      --env FILES="$(sorted_words "${linux_files[@]}" /usr/share/licenses/steamgauge/LICENSE)" \
      "${FEDORA_IMAGE:?}" bash /install-check-fedora.sh
    ;;
  *)
    echo "No install check is defined for ${target}." >&2
    exit 1
    ;;
esac
