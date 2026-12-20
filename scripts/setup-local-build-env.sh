#!/usr/bin/env bash
# Livecore Studio V1.2 — prepara o ambiente de build local do Tauri/Rust SEM sudo.
#
# O que faz (tudo em $HOME):
#   1. Instala o Rust (rustup, stable, perfil mínimo) se `cargo` não existir em ~/.cargo/bin.
#   2. Baixa os pacotes -dev do WebKitGTK 4.1 / GTK3 / libsoup3 / xdo / rsvg / ssl com
#      `apt-get download` (não exige privilégio) e extrai em ~/.local/share/livecore-build/sysroot.
#   3. Gera ~/.local/bin/livecore-build-env, que aponta PKG_CONFIG_SYSROOT_DIR/PKG_CONFIG_PATH
#      para o sysroot e coloca ~/.cargo/bin no PATH.
#
# Uso:
#   scripts/setup-local-build-env.sh            # prepara (idempotente)
#   source ~/.local/bin/livecore-build-env      # antes de qualquer `cargo`
#   cargo build --release --manifest-path src-tauri/Cargo.toml
#
# Observação: em uma máquina onde os pacotes -dev já estejam instalados no sistema
# (ex.: `sudo apt install libwebkit2gtk-4.1-dev libxdo-dev librsvg2-dev ...`), o
# sysroot local é desnecessário — basta o Rust e o `pkg-config` do sistema.
set -euo pipefail

BUILD_ROOT="${BUILD_ROOT:-$HOME/.local/share/livecore-build}"
SYSROOT="$BUILD_ROOT/sysroot"
DEBS="$BUILD_ROOT/debs"
ENV_FILE="$HOME/.local/bin/livecore-build-env"

# Dependências de compilação do Tauri 2 no Linux (equivalente ao que o guia oficial
# instala via apt): WebKitGTK 4.1, GTK3, libsoup3, JavaScriptCore, xdo, rsvg, ssl, glib.
PKGS=(
  libwebkit2gtk-4.1-dev
  libjavascriptcoregtk-4.1-dev
  libgtk-3-dev
  libsoup-3.0-dev
  libxdo-dev
  librsvg2-dev
  libssl-dev
  libglib2.0-dev
  libgdk-pixbuf-2.0-dev
  libcairo2-dev
  libpango1.0-dev
  libatk1.0-dev
  libharfbuzz-dev
  libdbus-1-dev
  libayatana-appindicator3-dev
  pkg-config
)

echo "== 1/3 Rust =="
if [ ! -x "$HOME/.cargo/bin/cargo" ]; then
  if ! command -v curl >/dev/null 2>&1; then
    echo "curl não encontrado; instale curl ou o Rust manualmente." >&2
    exit 1
  fi
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
else
  echo "cargo já presente em ~/.cargo/bin"
fi

echo "== 2/3 Sysroot local (apt-get download + dpkg-deb -x, sem sudo) =="
if command -v apt-get >/dev/null 2>&1 && command -v dpkg-deb >/dev/null 2>&1; then
  if [ -f "$SYSROOT/usr/lib/x86_64-linux-gnu/pkgconfig/webkit2gtk-4.1.pc" ]; then
    echo "sysroot já contém webkit2gtk-4.1.pc — pulando download"
  else
    mkdir -p "$DEBS" "$SYSROOT"
    # Resolve a árvore de dependências (sem recommends) e baixa todos os .deb.
    LIST="$(apt-cache depends --recurse --no-recommends --no-suggests --no-conflicts \
              --no-breaks --no-replaces --no-enhances "${PKGS[@]}" 2>/dev/null \
            | grep -E '^[A-Za-z0-9]' | sort -u || true)"
    LIST="$LIST $(printf '%s\n' "${PKGS[@]}")"
    ( cd "$DEBS" && echo "$LIST" | tr ' ' '\n' | sed '/^$/d' | sort -u \
        | xargs -r -n 20 apt-get download >/dev/null 2>&1 || true )
    for deb in "$DEBS"/*.deb; do dpkg-deb -x "$deb" "$SYSROOT"; done
    # Remove links simbólicos absolutos quebrados que apontam para bibliotecas do sistema
    # fora do sysroot (o linker usa os caminhos reais do sistema para o runtime).
    echo "sysroot pronto em $SYSROOT ($(du -sh "$SYSROOT" 2>/dev/null | cut -f1))"
  fi
else
  echo "apt-get/dpkg-deb indisponíveis; instale as dependências -dev pelo gerenciador da distro." >&2
fi

echo "== 3/3 ~/.local/bin/livecore-build-env =="
mkdir -p "$(dirname "$ENV_FILE")"
cat > "$ENV_FILE" <<'EOF'
#!/usr/bin/env bash
# Livecore Studio V1.2 — ambiente de build local (sem sudo)
# Uso: source ~/.local/bin/livecore-build-env
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
case ":$PATH:" in *":$CARGO_HOME/bin:"*) ;; *) export PATH="$CARGO_HOME/bin:$PATH" ;; esac
export LIVECORE_SYSROOT="${LIVECORE_SYSROOT:-$HOME/.local/share/livecore-build/sysroot}"
if [ -d "$LIVECORE_SYSROOT/usr/lib/x86_64-linux-gnu/pkgconfig" ]; then
  export PKG_CONFIG_SYSROOT_DIR="$LIVECORE_SYSROOT"
  export PKG_CONFIG_PATH="$LIVECORE_SYSROOT/usr/lib/x86_64-linux-gnu/pkgconfig:$LIVECORE_SYSROOT/usr/share/pkgconfig:$LIVECORE_SYSROOT/usr/lib/pkgconfig:/usr/lib/x86_64-linux-gnu/pkgconfig:/usr/share/pkgconfig"
fi
EOF
chmod +x "$ENV_FILE"
echo "pronto. Agora: source $ENV_FILE && cargo --version"
