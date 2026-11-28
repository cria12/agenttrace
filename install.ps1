<#
.SYNOPSIS
  Instalador do IA Ninja AgentTrace para Windows.

.DESCRIPTION
  Baixa o binário pronto da última release no GitHub, confere o SHA-256 e
  instala em %LOCALAPPDATA%\Programs\ianinja-agenttrace, adicionando a pasta
  ao PATH do usuário. Com -FromSource, compila a partir do repositório local.

.EXAMPLE
  irm https://raw.githubusercontent.com/cria12/agenttrace/main/install.ps1 | iex

.EXAMPLE
  .\install.ps1 -Version v0.2.0

.EXAMPLE
  .\install.ps1 -FromSource      # dentro do repositório clonado

.EXAMPLE
  .\install.ps1 -Uninstall
#>
[CmdletBinding()]
param(
    # Tag da release (ex.: v0.2.0). Padrão: a última publicada.
    [string]$Version = $env:AGENTTRACE_VERSION,
    # Pasta de instalação. Padrão: %LOCALAPPDATA%\Programs\ianinja-agenttrace.
    [string]$InstallDir = $env:AGENTTRACE_INSTALL_DIR,
    # Compila com cargo a partir deste repositório em vez de baixar.
    [switch]$FromSource,
    # Pula o build do dashboard web (só com -FromSource).
    [switch]$NoDashboard,
    # Remove o binário e tira a pasta do PATH.
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
# O Windows PowerShell 5.1 ainda pode vir com TLS 1.0, que o GitHub recusa.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$Repo = 'cria12/agenttrace'
$Bin = 'ianinja-agenttrace.exe'
$Target = 'x86_64-pc-windows-msvc'
if (-not $InstallDir) {
    $InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\ianinja-agenttrace'
}

function Say([string]$msg) { Write-Host "▸ $msg" -ForegroundColor Magenta }
function Warn([string]$msg) { Write-Host "! $msg" -ForegroundColor Yellow }
function Die([string]$msg) { Write-Host "✖ $msg" -ForegroundColor Red; throw $msg }

function Get-UserPath {
    $p = [Environment]::GetEnvironmentVariable('Path', 'User')
    if ($p) { $p.Split(';') | Where-Object { $_ } } else { @() }
}

function Set-UserPath([string[]]$parts) {
    [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')
}

function Same-Dir([string]$a, [string]$b) {
    $a.TrimEnd('\') -ieq $b.TrimEnd('\')
}

if ($Uninstall) {
    $exe = Join-Path $InstallDir $Bin
    if (Test-Path $exe) {
        Remove-Item $exe -Force
        Say "removido: $exe"
    } else {
        Warn "$exe não existe; nada a remover"
    }
    $rest = @(Get-UserPath | Where-Object { -not (Same-Dir $_ $InstallDir) })
    if ($rest.Count -ne @(Get-UserPath).Count) {
        Set-UserPath $rest
        Say "$InstallDir saiu do PATH do usuário"
    }
    if ((Test-Path $InstallDir) -and -not (Get-ChildItem $InstallDir -Force)) {
        Remove-Item $InstallDir
    }
    Say 'os dados de cada projeto ficam em <projeto>\.agenttrace (apague à mão se quiser)'
    return
}

New-Item -ItemType Directory -Force $InstallDir | Out-Null
$dest = Join-Path $InstallDir $Bin

if ($FromSource) {
    $src = $PSScriptRoot
    if (-not $src -or -not (Test-Path (Join-Path $src 'Cargo.toml'))) {
        Die 'rode o install.ps1 -FromSource de dentro do repositório do AgentTrace'
    }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Die 'cargo não encontrado. Instale o Rust em https://rustup.rs e rode de novo.'
    }
    if (-not $NoDashboard) {
        if (Get-Command npm -ErrorAction SilentlyContinue) {
            Say 'compilando o dashboard web (npm)…'
            Push-Location (Join-Path $src 'dashboard')
            try {
                if (-not (Test-Path node_modules)) { npm ci --no-audit --no-fund; if ($LASTEXITCODE) { Die 'npm ci falhou' } }
                npm run build --silent
                if ($LASTEXITCODE) { Die 'falha no build do dashboard (use -NoDashboard para instalar só a CLI)' }
            } finally { Pop-Location }
        } elseif (Test-Path (Join-Path $src 'dashboard\dist\index.html')) {
            Warn 'npm não encontrado; usando o dashboard já compilado em dashboard\dist'
        } else {
            Warn 'npm não encontrado; instalando sem o dashboard web (a API continua funcionando)'
        }
    }
    Say 'compilando ianinja-agenttrace em modo release…'
    cargo build --release --locked --manifest-path (Join-Path $src 'Cargo.toml')
    if ($LASTEXITCODE) { Die 'cargo build falhou' }
    Copy-Item (Join-Path $src "target\release\$Bin") $dest -Force
} else {
    $headers = @{ 'User-Agent' = 'agenttrace-installer' }
    if (-not $Version) {
        Say 'procurando a última release…'
        $Version = (Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest" -Headers $headers).tag_name
    }
    $name = "ianinja-agenttrace-$Version-$Target"
    $base = "https://github.com/$Repo/releases/download/$Version"
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("agenttrace-" + [guid]::NewGuid())
    New-Item -ItemType Directory $tmp | Out-Null
    try {
        $zip = Join-Path $tmp "$name.zip"
        Say "baixando $name.zip…"
        try {
            Invoke-WebRequest "$base/$name.zip" -OutFile $zip -Headers $headers -UseBasicParsing
            Invoke-WebRequest "$base/$name.zip.sha256" -OutFile "$zip.sha256" -Headers $headers -UseBasicParsing
        } catch {
            Die "não achei o binário Windows da release $Version. Releases: https://github.com/$Repo/releases (ou use -FromSource)"
        }
        $expected = ((Get-Content "$zip.sha256" -Raw).Trim() -split '\s+')[0].ToLower()
        $actual = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
        if ($expected -ne $actual) { Die "SHA-256 não confere (esperado $expected, veio $actual)" }
        Say 'SHA-256 conferido'
        Expand-Archive $zip -DestinationPath $tmp -Force
        Copy-Item (Join-Path $tmp "$name\$Bin") $dest -Force
    } finally {
        Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$ver = & $dest --version
Say "instalado: $dest ($ver)"

if (-not (Get-UserPath | Where-Object { Same-Dir $_ $InstallDir })) {
    Set-UserPath (@(Get-UserPath) + $InstallDir)
    Say "$InstallDir entrou no PATH do usuário (abra um terminal novo para valer)"
}
if (-not ($env:Path.Split(';') | Where-Object { $_ -and (Same-Dir $_ $InstallDir) })) {
    $env:Path = "$env:Path;$InstallDir"
}

Write-Host ''
Write-Host 'Pronto. Para começar:'
Write-Host '  cd C:\caminho\do\projeto'
Write-Host '  ianinja-agenttrace init'
Write-Host '  ianinja-agenttrace run "claude -p ""sua tarefa"""'
Write-Host '  ianinja-agenttrace serve      # dashboard em http://127.0.0.1:4545'
