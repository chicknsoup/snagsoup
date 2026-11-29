# Bootstraps gitignored vendor dependencies required to build and test SnagSoup:
#   1. vendor/zed       — pinned GPUI + DirectX 11 crates with patches/zed-gpui-standalone.patch applied
#   2. vendor/ocr-models — offline PP-OCRv4 detector + EasyOCR latin_g2 recognizer ONNX weights
#
# Idempotent: safe to run repeatedly both locally and in GitHub Actions (with actions/cache).

$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $zedCommit = '2f808b3c2de049ecfdbad0fdb26763cebfcaa3b4'
    $zedDir = Join-Path $root 'vendor/zed'
    $gpuiCargo = Join-Path $zedDir 'crates/gpui/Cargo.toml'
    $stampFile = Join-Path $zedDir '.snagsoup-patched-commit'

    $needsZedSetup = -not (Test-Path -LiteralPath $gpuiCargo)
    if (-not $needsZedSetup -and (Test-Path -LiteralPath $stampFile)) {
        $stamped = (Get-Content -LiteralPath $stampFile -Raw).Trim()
        if ($stamped -ne $zedCommit) {
            $needsZedSetup = $true
        }
    }

    if ($needsZedSetup) {
        Write-Host "==> Setting up vendor/zed ($zedCommit)..."
        if (Test-Path -LiteralPath $zedDir) {
            Remove-Item -Recurse -Force -LiteralPath $zedDir
        }
        New-Item -ItemType Directory -Force -Path (Join-Path $root 'vendor') | Out-Null

        git clone --filter=blob:none --no-checkout https://github.com/zed-industries/zed.git $zedDir
        if ($LASTEXITCODE) { throw 'git clone zed failed' }

        git -C $zedDir sparse-checkout init --cone
        if ($LASTEXITCODE) { throw 'git sparse-checkout init failed' }

        git -C $zedDir sparse-checkout set `
            crates/collections `
            crates/gpui `
            crates/gpui_macros `
            crates/gpui_shared_string `
            crates/gpui_util `
            crates/gpui_windows `
            crates/http_client `
            crates/refineable `
            crates/scheduler `
            crates/sum_tree `
            crates/ztracing `
            crates/ztracing_macro
        if ($LASTEXITCODE) { throw 'git sparse-checkout set failed' }

        git -C $zedDir checkout $zedCommit
        if ($LASTEXITCODE) { throw "git checkout $zedCommit failed" }

        $patchPath = Join-Path $root 'patches/zed-gpui-standalone.patch'
        git -C $zedDir apply --ignore-space-change --ignore-whitespace $patchPath
        if ($LASTEXITCODE) { throw 'git apply zed-gpui-standalone.patch failed' }

        $zedCommit | Set-Content -Encoding ascii -NoNewline -LiteralPath $stampFile
    } else {
        Write-Host "==> vendor/zed already initialized."
    }

    $ocrDir = Join-Path $root 'vendor/ocr-models'
    New-Item -ItemType Directory -Force -Path $ocrDir | Out-Null

    $models = @(
        @{
            Name = 'det.onnx'
            Url  = 'https://huggingface.co/SWHL/RapidOCR/resolve/main/PP-OCRv4/ch_PP-OCRv4_det_infer.onnx'
            MinBytes = 1000000
        },
        @{
            Name = 'rec_latin.onnx'
            Url  = 'https://huggingface.co/runemic-ai/easyocr-onnx/resolve/main/rec_latin.onnx'
            MinBytes = 5000000
        }
    )

    foreach ($m in $models) {
        $dest = Join-Path $ocrDir $m.Name
        $valid = (Test-Path -LiteralPath $dest) -and ((Get-Item -LiteralPath $dest).Length -ge $m.MinBytes)
        if (-not $valid) {
            Write-Host "==> Downloading OCR model $($m.Name)..."
            curl.exe --fail --location --silent --show-error --retry 3 $m.Url -o $dest
            if ($LASTEXITCODE) { throw "Failed to download $($m.Name) from $($m.Url)" }
        } else {
            Write-Host "==> OCR model $($m.Name) already cached."
        }
    }
} finally {
    Pop-Location
}
