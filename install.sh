#!/bin/sh
# Install the gaga command line tool from a GitHub release.
#
#   curl -fsSL https://raw.githubusercontent.com/alxgsv/gagarchive/main/install.sh | sh
#
# The script is POSIX sh. Everything runs from main on the last line, so a
# partly downloaded script does nothing.
set -eu

REPO=https://github.com/alxgsv/gagarchive
MAC_REQUIREMENT='=identifier "io.github.alxgsv.gagarchive.gaga" and anchor apple generic and certificate leaf[subject.OU] = "5YNM364C95"'

usage() {
    cat <<'EOF'
Install the gaga command line tool.

Usage: install.sh [options]

  --version <version>  Install this release instead of the latest one
  --dir <directory>    Install here instead of ~/.local/bin
  --no-modify-path     Leave the shell configuration alone
  -h, --help           Print this help

With curl, pass options after "sh -s --":

  curl -fsSL https://raw.githubusercontent.com/alxgsv/gagarchive/main/install.sh | sh -s -- --version 0.1.0
EOF
}

# Shorten paths in messages.
# shellcheck disable=SC2088
tilde() {
    case "$1" in
        "$HOME"/*) printf '~/%s' "${1#"$HOME"/}" ;;
        *) printf '%s' "$1" ;;
    esac
}

setup_style() {
    bold='' dim='' red='' green='' yellow='' ice='' sea='' reset=''
    tty=false unicode=false
    if [ -t 1 ] && [ "${TERM:-dumb}" != dumb ]; then
        tty=true
        if [ -z "${NO_COLOR:-}" ]; then
            esc=$(printf '\033')
            bold="${esc}[1m" dim="${esc}[2m" red="${esc}[31m" green="${esc}[32m"
            yellow="${esc}[33m" ice="${esc}[96m" sea="${esc}[34m" reset="${esc}[0m"
        fi
    fi
    case "${LC_ALL:-${LC_CTYPE:-${LANG:-}}}" in
        *[Uu][Tt][Ff]-8* | *[Uu][Tt][Ff]8*) unicode=true ;;
    esac
    ok='*' wave='~'
    if $unicode; then ok='✓' wave='≈'; fi
    # Without color, the two parts of the progress bar need different characters.
    still=$wave
    if [ -z "$sea" ]; then still='.'; fi
}

banner() {
    echo
    if $tty && $unicode; then
        cat <<EOF
${ice}                       ⣀⡴⢳⡀
                     ⢀⡜⠁  ⠙⠙⣆${reset}
${sea}  ⠤⠖⠋⠙⠲⠤⠤⠖⠋⠙⠲⠤⠤⠖⠋⠙⠲⠤${ice}⢞${sea}⠤⠖⠋⠙⠲⠤⠤⠖${ice}⡷${sea}⠤⠖⠋⠙⠲⠤⠤⠖⠋⠙⠲⠤⠤⠖⠋⠙⠲⠤${reset}
${ice}                    ⢮⡀       ⡽
                     ⠱⣄    ⢀⡞
                      ⠘⢦⢀⡔⢤⠏
                        ⠉${reset}
EOF
    fi
    printf '  %sGagarchive%s %scommand line installer%s\n\n' "$bold" "$reset" "$dim" "$reset"
}

step() { printf '  %s%s%s %s\n' "$green" "$ok" "$reset" "$1"; }
warn() { printf '  %s!%s %s\n' "$yellow" "$reset" "$1" >&2; }

die() {
    printf '\n  %serror:%s %s\n' "$red" "$reset" "$1" >&2
    shift
    for line; do printf '  %s\n' "$line" >&2; done
    echo >&2
    exit 1
}

# Say how to build from source where there is no ready-made binary.
unsupported() {
    die "$1" "Build gaga from source with Rust 1.94.1 or newer and a C toolchain:" \
        "  cargo install --locked --git $REPO gaga-cli"
}

have() { command -v "$1" >/dev/null 2>&1; }

cleanup() {
    if [ -n "$download_pid" ]; then
        kill "$download_pid" 2>/dev/null || :
        wait "$download_pid" 2>/dev/null || :
        printf '\r\033[K\033[?25h'
    fi
    rm -f "$staged" 2>/dev/null || :
    if [ -n "$tmp" ]; then rm -rf "$tmp" || :; fi
}

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Darwin)
            # uname reports x86_64 to a shell that runs under Rosetta.
            if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then
                arch=arm64
            fi
            [ "$arch" = arm64 ] || unsupported "There is no ready-made build for Intel Macs."
            target=aarch64-apple-darwin
            platform='macOS, Apple Silicon'
            ;;
        Linux)
            case "$arch" in
                x86_64 | amd64) ;;
                *) unsupported "There is no ready-made build for Linux on $arch." ;;
            esac
            glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null | sed -n 's/^glibc \([0-9][0-9]*\.[0-9][0-9]*\).*/\1/p')
            [ -n "$glibc" ] || unsupported "The Linux build needs glibc 2.34 or newer, and this system has none."
            if [ "${glibc%%.*}" -lt 2 ] || { [ "${glibc%%.*}" -eq 2 ] && [ "${glibc#*.}" -lt 34 ]; }; then
                unsupported "The Linux build needs glibc 2.34 or newer. This system has $glibc."
            fi
            target=x86_64-unknown-linux-gnu
            platform='Linux, x86-64'
            ;;
        *) die "gaga runs on macOS and Linux. This system is $os." ;;
    esac
}

# No --retry: with it, curl 8.14 on macOS exits with 0 after a 404.
fetch() {
    if have curl; then
        curl -fsSL --proto "$protocols" -o "$2" "$1"
    else
        wget -q -O "$2" "$1"
    fi
}

# Print the size of a download, or nothing if the server does not tell.
remote_size() {
    if have curl; then
        curl -fsSLI --proto "$protocols" "$1" 2>/dev/null | tr -d '\r' |
            awk '/^HTTP/ { size = 0 } tolower($1) == "content-length:" { size = $2 + 0 } END { if (size > 0) print size }'
    fi
}

draw_progress() {
    awk -v done="$1" -v total="$2" -v wave="$wave" -v still="$still" -v on="$ice" -v off="$dim" -v reset="$reset" 'BEGIN {
        width = 32
        part = done / total
        if (part > 1) part = 1
        for (i = 1; i <= width; i++)
            if (i <= part * width) full = full wave; else rest = rest still
        printf "\r  %s%s%s%s%s%s %3d%%  %.1f of %.1f MB ",
            on, full, reset, off, rest, reset, part * 100, done / 1e6, total / 1e6
    }'
}

# Download with the waterline filling up, on a terminal.
fetch_with_progress() {
    size=
    if $tty; then size=$(remote_size "$1") || size=; fi
    if [ -z "$size" ]; then
        fetch "$1" "$2"
        return
    fi
    printf '\033[?25l'
    # A known size means that curl is there. Run it directly, so that cleanup can stop it.
    curl -fsSL --proto "$protocols" -o "$2" "$1" 2>"$tmp/fetch-error" &
    download_pid=$!
    while kill -0 "$download_pid" 2>/dev/null; do
        received=0
        if [ -f "$2" ]; then received=$(($(wc -c <"$2"))); fi
        draw_progress "$received" "$size"
        sleep 0.1 2>/dev/null || sleep 1
    done
    fetched=0
    wait "$download_pid" || fetched=$?
    download_pid=
    printf '\r\033[K\033[?25h'
    if [ "$fetched" -ne 0 ]; then cat "$tmp/fetch-error" >&2; fi
    return "$fetched"
}

sha256() {
    if have sha256sum; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d ' ' -f 1
}

# Find the archive for this platform, and with it the version, in SHA256SUMS.
resolve_release() {
    if [ -n "$version" ]; then
        sums=$base/download/v$version/SHA256SUMS
    else
        sums=$base/latest/download/SHA256SUMS
    fi
    fetch "$sums" "$tmp/SHA256SUMS" ||
        die "Could not download $sums" "Check your connection and the version. Releases: $REPO/releases"
    found=$(awk -v suffix="-$target.tar.gz" '
        length($1) == 64 && $1 !~ /[^0-9a-f]/ && index($2, "gaga-cli-") == 1 {
            end = length($2) - length(suffix)
            if (end > 9 && substr($2, end + 1) == suffix) { print $1, substr($2, 10, end - 9); exit }
        }' "$tmp/SHA256SUMS")
    [ -n "$found" ] || die "This release has no gaga build for $platform." "Releases: $REPO/releases"
    checksum=${found%% *}
    listed=${found#* }
    case "$listed" in [!0-9]* | *[!0-9A-Za-z.+-]*) die "SHA256SUMS lists an invalid version." ;; esac
    if [ -n "$version" ] && [ "$version" != "$listed" ]; then
        die "Release $version lists a gaga build for version $listed."
    fi
    version=$listed
    name=gaga-cli-$version-$target
}

verify_signature() {
    codesign --verify --strict --check-notarization -R "$MAC_REQUIREMENT" "$1" 2>"$tmp/codesign" || {
        cat "$tmp/codesign" >&2
        die "The Apple signature or notarization check failed. Nothing was installed."
    }
}

# Refuse to replace a gaga that did not come from this script.
check_destination() {
    link=$dir/gaga
    if [ -L "$link" ]; then
        case "$(readlink "$link")" in
            gaga-[0-9]*) return ;;
        esac
    elif [ ! -e "$link" ]; then
        return
    fi
    die "$link already exists and was not installed by this script." \
        "Move it away, or choose another directory with --dir."
}

# Put the directory first on PATH for new shells.
configure_path() {
    case "$dir" in
        "$HOME"/*) shown="\$HOME/${dir#"$HOME"/}" ;;
        *) shown=$dir ;;
    esac
    line="export PATH=\"$shown:\$PATH\""
    case ":$PATH:" in
        *":$dir:"* | *":$dir/:"*) return ;;
    esac
    path_ready=false
    # These characters would change meaning inside the quoted line.
    newline='
'
    case "$dir" in
        *[\"\$\`:]* | *\\* | *"$newline"*)
            line=
            warn "$dir is not on your PATH, and its name needs quoting there."
            return
            ;;
    esac
    rc=
    shell=${SHELL:-}
    case "${shell##*/}" in
        zsh) rc=${ZDOTDIR:-$HOME}/.zshrc ;;
        bash)
            if [ "$os" = Darwin ]; then
                rc=$HOME/.bash_profile
                for file in .bash_profile .bash_login .profile; do
                    if [ -f "$HOME/$file" ]; then rc=$HOME/$file; break; fi
                done
            else
                rc=$HOME/.bashrc
            fi
            ;;
        fish)
            rc=${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/gaga.fish
            line="fish_add_path --path \"$shown\""
            ;;
    esac
    if ! $modify_path || [ -z "$rc" ]; then
        warn "$(tilde "$dir") is not on your PATH."
        return
    fi
    if [ -f "$rc" ] && grep -qxF "$line" "$rc"; then
        rc_ready=true
        step "PATH is already set in $(tilde "$rc")"
    elif mkdir -p "${rc%/*}" 2>/dev/null && { printf '\n# Gagarchive\n%s\n' "$line" >>"$rc"; } 2>/dev/null; then
        rc_ready=true
        step "Added $(tilde "$dir") to PATH in $(tilde "$rc")"
    else
        warn "Could not write $(tilde "$rc")."
    fi
}

finish() {
    if ! $path_ready; then
        if $rc_ready; then
            printf '\n  Open a new terminal, or run this in the current one:\n'
        elif [ -n "$line" ]; then
            printf '\n  Add this line to your shell configuration:\n'
        fi
        if [ -n "$line" ]; then printf '\n    %s%s%s\n' "$bold" "$line" "$reset"; fi
    else
        active=$(command -v gaga || :)
        if [ -n "$active" ] && [ "$active" != "$dir/gaga" ]; then
            warn "Your shell finds $active first. Remove it, or put $dir earlier on PATH."
        fi
    fi
    cat <<EOF

  ${bold}Try it on a local directory${reset}

    gaga pack ./photos -o photos.gga --index
    gaga ls photos.ggi '**/*birthday*.jpg'

  ${dim}Deep Archive setup  $REPO/blob/main/docs/aws-setup.md
  All commands        gaga --help${reset}

EOF
}

main() {
    version='' dir='' modify_path=true path_ready=true rc_ready=false
    tmp='' staged='' download_pid=''
    setup_style
    while [ $# -gt 0 ]; do
        case "$1" in
            --version | --dir)
                [ -n "${2:-}" ] || die "$1 needs a value."
                if [ "$1" = --dir ]; then
                    dir=$2
                else
                    version=${2#v}
                    case "$version" in '' | [!0-9]* | *[!0-9A-Za-z.+-]*) die "Invalid version: $2" ;; esac
                fi
                shift
                ;;
            --no-modify-path) modify_path=false ;;
            -h | --help) usage; exit ;;
            *) die "Unknown option: $1" "Run with --help to see the options." ;;
        esac
        shift
    done

    # Under sudo, the default directory would belong to root and not to the user.
    if [ "$(id -u)" -eq 0 ] && [ "${SUDO_USER:-root}" != root ]; then
        [ -n "$dir" ] || die "Run this without sudo. gaga installs into your home directory." \
            "For a system-wide install, add --dir /usr/local/bin."
        modify_path=false
    fi
    [ -n "${HOME:-}" ] || die "HOME is not set."
    have curl || have wget || die "Install curl or wget first."
    have sha256sum || have shasum || die "Install sha256sum or shasum first."
    for tool in tar gzip; do have "$tool" || die "Install $tool first."; done

    # GAGA_RELEASES_URL points the tests, or a mirror, at another server.
    base=${GAGA_RELEASES_URL:-$REPO/releases}
    case "$base" in https:*) protocols='=https' ;; *) protocols='=http,https' ;; esac

    banner
    detect_target
    dir=${dir:-$HOME/.local/bin}
    mkdir -p -- "$dir" 2>/dev/null && [ -w "$dir" ] || die "Cannot write to $dir." "Choose another directory with --dir."
    dir=$(CDPATH='' cd -- "$dir" && pwd)
    check_destination

    trap cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP
    tmp=$(mktemp -d "${TMPDIR:-/tmp}/gaga-install.XXXXXX")

    resolve_release
    step "Found gaga $version for $platform"

    fetch_with_progress "$base/download/v$version/$name.tar.gz" "$tmp/gaga.tar.gz" || die "The download failed. Try again."
    [ "$(sha256 "$tmp/gaga.tar.gz")" = "$checksum" ] ||
        die "The checksum of $name.tar.gz does not match. Nothing was installed."
    tar -xzf "$tmp/gaga.tar.gz" -C "$tmp" "$name/gaga"
    if [ "$os" = Darwin ]; then
        verify_signature "$tmp/$name/gaga"
        step "Downloaded, checked the SHA-256 and the Apple notarization"
    else
        step "Downloaded and checked the SHA-256"
    fi

    # Run the new binary before switching to it. /tmp may forbid execution.
    staged=$dir/.gaga-$version.$$
    cp "$tmp/$name/gaga" "$staged"
    chmod 755 "$staged"
    "$staged" --version >/dev/null || die "gaga $version does not run on this system. Nothing was installed."
    # Older versions stay, because an unfinished job resumes only with the version that started it.
    mv -f "$staged" "$dir/gaga-$version"
    # Replace the link in one step, so that gaga is never missing.
    staged=$dir/.gaga-link.$$
    ln -s "gaga-$version" "$staged"
    mv -f "$staged" "$dir/gaga"
    staged=
    step "Installed $(tilde "$dir/gaga")"

    configure_path
    finish
}

main "$@"
