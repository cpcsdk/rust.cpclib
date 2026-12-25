/// The folder of `bin/` with the `cpclib-lsp` of a system and processor (Node's
/// names of them). The macOS one runs on both processors.
export function bundledFolder(platform: string, arch: string): string {
    if (platform === 'darwin') {
        return 'macos';
    }
    const system = platform === 'win32' ? 'windows' : 'linux';
    return arch === 'arm64' ? `${system}-arm64` : system;
}
