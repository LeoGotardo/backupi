# backupi

Backup e gravação de cartões SD de Raspberry Pi, para Linux e Windows (Rust + Tauri).

- **Backup**: cartão → `.img.zst` ou `.zip` (zip64). Copia só os blocos usados do ext4 e zera o
  espaço livre, então a imagem fica pequena. Partições que não são ext4 (FAT, LUKS…) e ext4 com
  journal pendente (cartão tirado do Pi ligado) são copiadas inteiras. A imagem vai até o fim da
  última partição e restaura num cartão igual ou maior.
- **Gravar**: `.img`, `.img.zst`, `.img.xz` ou `.zip` → cartão, e depois relê o cartão para
  conferir.

Só aparecem discos removíveis (USB/SD), nunca o disco do sistema. Antes de gravar, o app pede
confirmação nomeando o cartão que vai ser apagado.

**Configurações** (engrenagem no canto superior direito): idioma (automático pelo sistema,
português ou inglês), tema claro ou escuro, e as pastas padrão para salvar backups e abrir imagens.

## Rodar

Pré-requisitos: [Rust](https://rustup.rs), Node 20+ e as
[dependências do Tauri](https://tauri.app/start/prerequisites/) (no Ubuntu:
`sudo apt install libwebkit2gtk-4.1-dev libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev build-essential file`).

```sh
npm install
npm run tauri dev      # desenvolvimento
npm run tauri build    # instalador (.deb/.rpm no Linux, .msi/.exe no Windows)
cd src-tauri && cargo test   # testes (Linux; usam mkfs.ext4, debugfs, sfdisk, xz, python3)
```

- **Linux:** o acesso ao cartão é feito por um processo separado elevado com `pkexec` (pede a
  senha a cada operação). Se a janela abrir em branco no Wayland, use
  `WEBKIT_DISABLE_DMABUF_RENDERER=1 npm run tauri dev`.
- **Windows:** o app pede admin (UAC) ao abrir. Em desenvolvimento, rode o `npm run tauri dev` num
  terminal de administrador. O código Windows compila, mas ainda não foi testado num Windows de
  verdade.

## Estado

Projeto de teste. Os testes automáticos cobrem o backup e a gravação com cartões sintéticos
(ext4 de vários tamanhos, crescido com `resize2fs`, journal pendente, `.zst`, `.zip`, `.xz`).
Teste com o seu próprio cartão de reserva antes de confiar nele para a única cópia de algo.
