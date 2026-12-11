<#
.SYNOPSIS
    Bo cai dat moi truong Rust + MinGW-w64 (w64devkit) portable vao duy nhat thu muc env\ cua du an Discord Lite.
.DESCRIPTION
    Tai va cai dat co lap 100% w64devkit (~66 MB, gom gcc/g++/ar/make/cmake), rustup va Rust toolchain
    vao <ProjectRoot>\env\ ma khong sua System/User PATH hay thu muc .cargo/.rustup cua may.
    Du lieu nguoi dung cua app (cau hinh, phien dang nhap) van duoc giu nguyen tren o C (%LOCALAPPDATA%),
    tuyet doi khong luu chung vao thu muc env\.
.PARAMETER ProjectRoot
    Duong dan thu muc goc cua du an (chua Cargo.toml).
.PARAMETER LockFile
    Duong dan toi file toolchain.lock.json (mac dinh: <ProjectRoot>\scripts\toolchain.lock.json).
.PARAMETER SkipBuild
    Neu bat, chi cai moi truong va tai thu vien (cargo fetch), khong chay cargo build --release.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$ProjectRoot,

    [Parameter(Mandatory = $false)]
    [string]$LockFile = "",

    [Parameter(Mandatory = $false)]
    [switch]$SkipBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Ep ma hoa UTF-8 cho console de hien thi tieng Viet co dau khong bi loi font
[Console]::InputEncoding  = [System.Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$OutputEncoding           = [System.Text.UTF8Encoding]::new($false)

# Bat TLS 1.2 cho Windows PowerShell 5.1 khi tai tu GitHub / static.rust-lang.org
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$script:LogPath = $null
$script:MAX_DOWNLOAD_RETRIES = 3

<#
.SYNOPSIS
    Ghi dong log ra man hinh (kem mau sac) va noi vao env\install.log.
.PARAMETER Message
    Noi dung thong bao tieng Viet (cho phep chuoi rong de in dong trong).
.PARAMETER Level
    Muc do thong bao: INFO, OK, WARN, ERROR.
#>
function Write-Log {
    param(
        [Parameter(Mandatory = $true)]
        [AllowEmptyString()]
        [string]$Message,

        [ValidateSet("INFO", "OK", "WARN", "ERROR")]
        [string]$Level = "INFO"
    )

    $timestamp = Get-Date -Format "yyyy-MM-dd HH:mm:ss"
    $line = "[$timestamp] [$Level] $Message"

    $color = switch ($Level) {
        "OK"    { "Green" }
        "WARN"  { "Yellow" }
        "ERROR" { "Red" }
        default { "Cyan" }
    }

    Write-Host $Message -ForegroundColor $color

    if ($script:LogPath) {
        try {
            Add-Content -LiteralPath $script:LogPath -Value $line -Encoding UTF8
        } catch {
            # Khong lam gian doan cai dat neu ghi log tam thoi that bai
        }
    }
}

<#
.SYNOPSIS
    Doc va kiem tra tinh hop le cua file scripts\toolchain.lock.json.
.PARAMETER Path
    Duong dan tuyet doi toi file JSON lock.
.OUTPUTS
    PSCustomObject chua cau hinh rustup, rust, mingw da duoc xac thuc.
.NOTES
    Nem loi neu file thieu, JSON hong, thieu truong bat buoc, URL khong phai HTTPS,
    hoac SHA256 khong dung 64 ky tu hex.
#>
function Read-ToolchainLock {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path
    )

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Không tìm thấy file cấu hình phiên bản: $Path"
    }

    try {
        $raw = Get-Content -LiteralPath $Path -Raw -Encoding UTF8
        $lock = $raw | ConvertFrom-Json
    } catch {
        throw "File toolchain.lock.json bị lỗi định dạng JSON: $($_.Exception.Message)"
    }

    if ($null -eq $lock) {
        throw "File toolchain.lock.json rỗng."
    }

    $requiredChecks = @(
        @{ Name = "rustup.version";    Val = $lock.rustup.version },
        @{ Name = "rustup.url";        Val = $lock.rustup.url },
        @{ Name = "rustup.sha256";     Val = $lock.rustup.sha256 },
        @{ Name = "rust.version";      Val = $lock.rust.version },
        @{ Name = "rust.host";         Val = $lock.rust.host },
        @{ Name = "rust.profile";      Val = $lock.rust.profile },
        @{ Name = "mingw.release_tag"; Val = $lock.mingw.release_tag },
        @{ Name = "mingw.url";         Val = $lock.mingw.url },
        @{ Name = "mingw.sha256";      Val = $lock.mingw.sha256 }
    )

    foreach ($item in $requiredChecks) {
        if ([string]::IsNullOrWhiteSpace([string]$item.Val)) {
            throw "File toolchain.lock.json thiếu trường bắt buộc: $($item.Name)"
        }
    }

    if ($lock.rustup.url -notmatch '^https://' -or $lock.mingw.url -notmatch '^https://') {
        throw "Tất cả URL trong toolchain.lock.json bắt buộc phải dùng HTTPS."
    }

    $shaRegex = '^[0-9a-fA-F]{64}$'
    if ($lock.rustup.sha256 -notmatch $shaRegex) {
        throw "SHA256 của rustup không hợp lệ (cần đúng 64 ký tự hex)."
    }
    if ($lock.mingw.sha256 -notmatch $shaRegex) {
        throw "SHA256 của mingw không hợp lệ (cần đúng 64 ký tự hex)."
    }

    return $lock
}

<#
.SYNOPSIS
    Tai file tu Internet vao duong dan .partial voi co che resume va thu lai co gioi han.
.PARAMETER Url
    URL nguon HTTPS.
.PARAMETER OutFile
    Duong dan dich (nen la file .partial).
.NOTES
    Uu tien curl.exe co san tren Windows 10/11 voi --continue-at - de noi tiep khi mang dut giua chung.
    Neu that bai sau toi da 3 lan thu, xoa file .partial de tranh de lai du lieu hong.
#>
function Invoke-DownloadFile {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Url,

        [Parameter(Mandatory = $true)]
        [string]$OutFile
    )

    if ($Url -notmatch '^https://') {
        throw "Chỉ cho phép tải từ URL HTTPS an toàn: $Url"
    }

    $parentDir = Split-Path -Parent $OutFile
    if (-not (Test-Path -LiteralPath $parentDir)) {
        New-Item -ItemType Directory -Force -Path $parentDir | Out-Null
    }

    $curlCmd = Get-Command -Name "curl.exe" -ErrorAction SilentlyContinue
    $lastError = $null

    for ($attempt = 1; $attempt -le $script:MAX_DOWNLOAD_RETRIES; $attempt++) {
        try {
            if ($attempt -gt 1) {
                $waitSec = $attempt * 2
                Write-Log "Thử tải lại lần $attempt/$($script:MAX_DOWNLOAD_RETRIES) sau ${waitSec}s..." "WARN"
                Start-Sleep -Seconds $waitSec
            }

            if ($null -ne $curlCmd) {
                # Dung --continue-at - de noi tiep file .partial neu mang cham/dut giua chung,
                # va --fail de HTTP 4xx/5xx tra ma loi ro rang thay vi luu trang HTML loi
                & $curlCmd.Source --fail --location --continue-at - --connect-timeout 20 --retry 2 --output $OutFile $Url
                if ($LASTEXITCODE -ne 0) {
                    throw "curl.exe trả về mã lỗi $LASTEXITCODE"
                }
            } else {
                if (Test-Path -LiteralPath $OutFile) {
                    Remove-Item -LiteralPath $OutFile -Force -ErrorAction SilentlyContinue
                }
                # Tat thanh tien trinh mac dinh cua PS 5.1 de tranh cham 5-10 lan khi tai file lon
                $prevProgress = $ProgressPreference
                $ProgressPreference = "SilentlyContinue"
                try {
                    Invoke-WebRequest -Uri $Url -OutFile $OutFile -UseBasicParsing -TimeoutSec 600
                } finally {
                    $ProgressPreference = $prevProgress
                }
            }

            if (-not (Test-Path -LiteralPath $OutFile -PathType Leaf)) {
                throw "File tải về không tồn tại sau khi hoàn tất."
            }

            $size = (Get-Item -LiteralPath $OutFile).Length
            if ($size -le 0) {
                throw "File tải về bị rỗng (0 byte)."
            }

            return
        } catch {
            $lastError = $_.Exception.Message
            if (Test-Path -LiteralPath $OutFile) {
                Remove-Item -LiteralPath $OutFile -Force -ErrorAction SilentlyContinue
            }
        }
    }

    throw "Không thể tải file từ $Url sau $($script:MAX_DOWNLOAD_RETRIES) lần thử. Lỗi cuối: $lastError"
}

<#
.SYNOPSIS
    Kiem tra ma bam SHA256 cua file da tai so voi gia tri pin trong lock file.
.PARAMETER FilePath
    Duong dan file can kiem tra.
.PARAMETER ExpectedHash
    Chuoi SHA256 64 ky tu hex mong doi.
.NOTES
    Neu khong khop, xoa ngay file de ngan giai nen hoac thuc thi file hong/bi thay doi.
#>
function Assert-Sha256 {
    param(
        [Parameter(Mandatory = $true)]
        [string]$FilePath,

        [Parameter(Mandatory = $true)]
        [string]$ExpectedHash
    )

    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) {
        throw "Không tìm thấy file để kiểm tra SHA256: $FilePath"
    }

    $actual = (Get-FileHash -LiteralPath $FilePath -Algorithm SHA256).Hash
    if ($actual -ine $ExpectedHash) {
        Remove-Item -LiteralPath $FilePath -Force -ErrorAction SilentlyContinue
        throw "Kiểm tra SHA256 THẤT BẠI cho $(Split-Path -Leaf $FilePath)! Mong đợi: $ExpectedHash | Thực tế: $actual"
    }

    Write-Log "  [OK] Xác minh SHA256 hợp lệ: $($actual.Substring(0, 16))..." "OK"
}

<#
.SYNOPSIS
    Thiet lap bien moi truong co lap 100% trong tien trinh hien tai tro vao thu muc env\.
.PARAMETER EnvRoot
    Duong dan thu muc <ProjectRoot>\env.
.NOTES
    Khong bao gio sua LOCALAPPDATA / APPDATA / USERPROFILE de giu du lieu nguoi dung
    (cau hinh, phien dang nhap) nguyen ven tren o C.
#>
function Set-IsolatedEnvironment {
    param(
        [Parameter(Mandatory = $true)]
        [string]$EnvRoot
    )

    $rustupHome = Join-Path $EnvRoot "rustup"
    $cargoHome  = Join-Path $EnvRoot "cargo"
    $mingwHome  = Join-Path $EnvRoot "mingw64"
    $tmpHome    = Join-Path $EnvRoot "tmp"

    $env:RUSTUP_HOME = $rustupHome
    $env:CARGO_HOME  = $cargoHome
    $env:TEMP        = $tmpHome
    $env:TMP         = $tmpHome

    # Chi dinh ro C/C++ compiler, archiver va linker cho cc-rs va rustc GNU
    $gccPath = Join-Path $mingwHome "bin\gcc.exe"
    $gxxPath = Join-Path $mingwHome "bin\g++.exe"
    $arPath  = Join-Path $mingwHome "bin\ar.exe"
    # w64devkit bien dich GCC tinh khong co libgcc_eh.a; bat link-self-contained=yes de rustc
    # dung linker & libgcc_eh.a tich hop san trong toolchain, con CC/CXX/AR van dung w64devkit.
    Remove-Item Env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER -ErrorAction SilentlyContinue
    $env:RUSTFLAGS                 = "-C link-self-contained=yes"
    $env:CC_x86_64_pc_windows_gnu  = $gccPath
    $env:CXX_x86_64_pc_windows_gnu = $gxxPath
    $env:AR_x86_64_pc_windows_gnu                  = $arPath

    $sysRoot = $env:SystemRoot
    if ([string]::IsNullOrWhiteSpace($sysRoot)) {
        $sysRoot = "C:\Windows"
    }

    $env:PATH = @(
        (Join-Path $cargoHome "bin"),
        (Join-Path $mingwHome "bin"),
        (Join-Path $sysRoot "System32"),
        $sysRoot,
        (Join-Path $sysRoot "System32\Wbem"),
        (Join-Path $sysRoot "System32\WindowsPowerShell\v1.0")
    ) -join ";"
}

<#
.SYNOPSIS
    Cai dat w64devkit (MinGW-w64 gon nhe ~66 MB) vao env\mingw64 (idempotent + atomic staging).
.PARAMETER EnvRoot
    Duong dan thu muc env\.
.PARAMETER MingwLock
    Doi tuong cau hinh mingw tu toolchain.lock.json.
.NOTES
    Giai nen goi tu giai nen .7z.exe vao thu muc staging roi doi ten nguyen tu
    staging\w64devkit -> env\mingw64 de giu dong bo duong dan voi chay.bat va mo_env.bat.
#>
function Install-MinGW {
    param(
        [Parameter(Mandatory = $true)]
        [string]$EnvRoot,

        [Parameter(Mandatory = $true)]
        [pscustomobject]$MingwLock
    )

    $mingwDir = Join-Path $EnvRoot "mingw64"
    $gccExe   = Join-Path $mingwDir "bin\gcc.exe"

    if (Test-Path -LiteralPath $gccExe -PathType Leaf) {
        Write-Log "[1/4] Đã có MinGW-w64 (w64devkit) tại $mingwDir — bỏ qua tải lại." "OK"
        return
    }

    # Neu thu muc mingw64 ton tai nhung thieu gcc.exe (hong do lan chay truoc), xoa sach de cai lai
    if (Test-Path -LiteralPath $mingwDir) {
        Write-Log "Phát hiện thư mục env\mingw64 không đầy đủ, đang dọn dẹp để cài mới..." "WARN"
        Remove-Item -LiteralPath $mingwDir -Recurse -Force
    }

    $tmpDir  = Join-Path $EnvRoot "tmp"
    $partial = Join-Path $tmpDir "w64devkit.7z.exe.partial"
    $sfxExe  = Join-Path $tmpDir "w64devkit.7z.exe"
    $staging = Join-Path $tmpDir "mingw-staging"

    Write-Log "[1/4] Đang tải w64devkit portable ($($MingwLock.release_tag), ~66 MB)..." "INFO"
    Invoke-DownloadFile -Url $MingwLock.url -OutFile $partial

    Write-Log "  Đang kiểm tra mã SHA256 của gói w64devkit..." "INFO"
    Assert-Sha256 -FilePath $partial -ExpectedHash $MingwLock.sha256

    if (Test-Path -LiteralPath $sfxExe) {
        Remove-Item -LiteralPath $sfxExe -Force
    }
    Move-Item -LiteralPath $partial -Destination $sfxExe

    # Don sach staging cu neu lan chay truoc bi tat giua chung (S6)
    if (Test-Path -LiteralPath $staging) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path $staging | Out-Null

    Write-Log "  Đang giải nén w64devkit vào thư mục tạm..." "INFO"
    # w64devkit.7z.exe la goi 7-Zip SFX chuan: -y (tu dong y) -o<thu_muc> (khong co dau cach sau -o)
    & $sfxExe -y "-o$staging" | Out-Null
    $extractExit = $LASTEXITCODE
    Remove-Item -LiteralPath $sfxExe -Force -ErrorAction SilentlyContinue

    if ($extractExit -ne 0) {
        Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
        throw "Giải nén w64devkit thất bại (mã lỗi $extractExit)."
    }

    $extractedKit = Join-Path $staging "w64devkit"
    if (-not (Test-Path -LiteralPath (Join-Path $extractedKit "bin\gcc.exe") -PathType Leaf)) {
        Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
        throw "Gói w64devkit giải nén ra không chứa w64devkit\bin\gcc.exe như mong đợi."
    }

    # Doi ten nguyen tu sang env\mingw64: chi xuat hien khi giai nen & xac thuc hoan tat
    Move-Item -LiteralPath $extractedKit -Destination $mingwDir
    Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue

    Write-Log "  [OK] Đã cài xong w64devkit vào $mingwDir" "OK"
}

<#
.SYNOPSIS
    Chay lenh native va thu stdout/stderr an toan tren PowerShell 5.1.
.DESCRIPTION
    Tren PowerShell 5.1, khi $ErrorActionPreference = "Stop", chuyen huong 2>&1 se
    bien moi dong ghi ra stderr (vd: "warn: no toolchain installed" cua rustup) thanh
    loi terminating. Ham nay tam ha ErrorActionPreference ve Continue de thu output
    va giu nguyen $LASTEXITCODE.
.PARAMETER FilePath
    Duong dan hoac ten lenh thuc thi.
.PARAMETER Arguments
    Danh sach tham so truyen vao lenh.
#>
function Invoke-NativeCapture {
    param(
        [Parameter(Mandatory = $true)]
        [string]$FilePath,

        [Parameter(Mandatory = $false)]
        [string[]]$Arguments = @()
    )

    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        return @(& $FilePath @Arguments 2>&1 | ForEach-Object { [string]$_ })
    } finally {
        $ErrorActionPreference = $prevEap
    }
}

<#
.SYNOPSIS
    Cai dat rustup va Rust toolchain (x86_64-pc-windows-gnu) vao env\rustup & env\cargo.
.PARAMETER EnvRoot
    Duong dan thu muc env\.
.PARAMETER Lock
    Doi tuong cau hinh tong tu toolchain.lock.json.
#>
function Install-RustToolchain {
    param(
        [Parameter(Mandatory = $true)]
        [string]$EnvRoot,

        [Parameter(Mandatory = $true)]
        [pscustomobject]$Lock
    )

    $cargoBin  = Join-Path $EnvRoot "cargo\bin"
    $rustupExe = Join-Path $cargoBin "rustup.exe"
    $tmpDir    = Join-Path $EnvRoot "tmp"

    if (-not (Test-Path -LiteralPath $rustupExe -PathType Leaf)) {
        $installer = Join-Path $tmpDir "rustup-init.exe.partial"
        $readyExe  = Join-Path $tmpDir "rustup-init.exe"

        Write-Log "[2/4] Đang tải rustup-init v$($Lock.rustup.version) (~14 MB)..." "INFO"
        Invoke-DownloadFile -Url $Lock.rustup.url -OutFile $installer
        Assert-Sha256 -FilePath $installer -ExpectedHash $Lock.rustup.sha256

        if (Test-Path -LiteralPath $readyExe) {
            Remove-Item -LiteralPath $readyExe -Force
        }
        Move-Item -LiteralPath $installer -Destination $readyExe

        Write-Log "  Đang cài đặt rustup cô lập vào env\rustup và env\cargo..." "INFO"
        # Dung --default-toolchain none de tach rieng buoc cai rustup va buoc cai dung version pin
        & $readyExe -y --no-modify-path --default-host $Lock.rust.host --default-toolchain none --profile $Lock.rust.profile
        $exitCode = $LASTEXITCODE
        Remove-Item -LiteralPath $readyExe -Force -ErrorAction SilentlyContinue

        if ($exitCode -ne 0) {
            throw "Cài đặt rustup-init thất bại (mã lỗi $exitCode)."
        }
        Write-Log "  [OK] Đã cài xong rustup." "OK"
    } else {
        Write-Log "[2/4] Đã có rustup tại $rustupExe — bỏ qua tải lại." "OK"
    }

    $toolchainName = "$($Lock.rust.version)-$($Lock.rust.host)"
    $installedList = (Invoke-NativeCapture -FilePath $rustupExe -Arguments @("toolchain", "list")) -join "`n"

    if ($installedList -notmatch [regex]::Escape($toolchainName)) {
        Write-Log "[3/4] Đang cài đặt Rust toolchain $toolchainName (profile: $($Lock.rust.profile))..." "INFO"
        & $rustupExe toolchain install $toolchainName --profile $Lock.rust.profile
        if ($LASTEXITCODE -ne 0) {
            throw "Không thể cài đặt Rust toolchain $toolchainName (mã lỗi $LASTEXITCODE)."
        }
    } else {
        Write-Log "[3/4] Đã có Rust toolchain $toolchainName — bỏ qua tải lại." "OK"
    }

    & $rustupExe default $toolchainName
    if ($LASTEXITCODE -ne 0) {
        throw "Không thể đặt toolchain mặc định $toolchainName."
    }

    if ($null -ne $Lock.rust.components) {
        foreach ($comp in $Lock.rust.components) {
            if (-not [string]::IsNullOrWhiteSpace([string]$comp)) {
                & $rustupExe component add $comp --toolchain $toolchainName
                if ($LASTEXITCODE -ne 0) {
                    Write-Log "Cảnh báo: không thể cài component '$comp' (tiếp tục cài đặt)." "WARN"
                }
            }
        }
    }

    Write-Log "  [OK] Rust toolchain $toolchainName đã sẵn sàng." "OK"
}

<#
.SYNOPSIS
    Xac minh cac cong cu trong env\ hoat dong dung, sau do tai thu vien va build du an.
.PARAMETER ProjectRoot
    Duong dan goc du an.
.PARAMETER EnvRoot
    Duong dan thu muc env\.
.PARAMETER SkipBuild
    Neu true thi chi chay cargo fetch, bo qua cargo build --release.
#>
function Invoke-VerifyAndBuild {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectRoot,

        [Parameter(Mandatory = $true)]
        [string]$EnvRoot,

        [Parameter(Mandatory = $true)]
        [bool]$SkipBuild
    )

    Write-Log "[4/4] Đang kiểm tra môi trường trong env\..." "INFO"

    $gccVer   = (Invoke-NativeCapture -FilePath "gcc"   -Arguments @("--version") | Select-Object -First 1)
    $rustcVer = (Invoke-NativeCapture -FilePath "rustc" -Arguments @("--version") | Select-Object -First 1)
    $cargoVer = (Invoke-NativeCapture -FilePath "cargo" -Arguments @("--version") | Select-Object -First 1)

    if ($LASTEXITCODE -ne 0) {
        throw "Kiểm tra công cụ thất bại sau khi cài đặt."
    }

    Write-Log "  - GCC  : $gccVer" "INFO"
    Write-Log "  - Rustc: $rustcVer" "INFO"
    Write-Log "  - Cargo: $cargoVer" "INFO"

    Push-Location -LiteralPath $ProjectRoot
    try {
        Write-Log "  Đang tải các thư viện Rust của dự án (cargo fetch)..." "INFO"
        & cargo fetch
        if ($LASTEXITCODE -ne 0) {
            throw "Tải thư viện dự án (cargo fetch) thất bại (mã lỗi $LASTEXITCODE)."
        }

        if (-not $SkipBuild) {
            Write-Log "  Đang biên dịch Discord Lite bản tối ưu (cargo build --release)..." "INFO"
            & cargo build --release
            if ($LASTEXITCODE -ne 0) {
                throw "Biên dịch dự án (cargo build --release) thất bại (mã lỗi $LASTEXITCODE)."
            }
            Write-Log "  [OK] Đã biên dịch thành công: target\release\discord-lite.exe" "OK"
        } else {
            Write-Log "  [OK] Đã tải xong thư viện (bỏ qua bước build theo tùy chọn -SkipBuild)." "OK"
        }
    } finally {
        Pop-Location
    }
}

<#
.SYNOPSIS
    Tao bieu tuong (shortcut) "Discord Lite.lnk" truc tiep tren man hinh Desktop.
.DESCRIPTION
    Dung [Environment]::GetFolderPath('Desktop') de ho tro ca Desktop mac dinh lan
    Desktop chuyen huong OneDrive, tro thang toi target\release\discord-lite.exe
    kem icon assets\discord.ico.
.PARAMETER ProjectRoot
    Duong dan goc du an.
#>
function New-DesktopShortcut {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectRoot
    )

    $exePath = Join-Path $ProjectRoot "target\release\discord-lite.exe"
    if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) {
        Write-Log "  [CẢNH BÁO] Chưa có $exePath — bỏ qua tạo biểu tượng Desktop." "WARN"
        return
    }

    $desktopDir = [Environment]::GetFolderPath("Desktop")
    if ([string]::IsNullOrWhiteSpace($desktopDir) -or -not (Test-Path -LiteralPath $desktopDir -PathType Container)) {
        Write-Log "  [CẢNH BÁO] Không xác định được thư mục Desktop — bỏ qua tạo biểu tượng." "WARN"
        return
    }

    $lnkPath  = Join-Path $desktopDir "Discord Lite.lnk"
    $iconPath = Join-Path $ProjectRoot "assets\discord.ico"
    $wsh      = $null
    try {
        $wsh = New-Object -ComObject WScript.Shell
        $sc  = $wsh.CreateShortcut($lnkPath)
        $sc.TargetPath       = $exePath
        $sc.WorkingDirectory = $ProjectRoot
        $sc.Description      = "Discord Lite"
        if (Test-Path -LiteralPath $iconPath -PathType Leaf) {
            $sc.IconLocation = "$iconPath,0"
        }
        $sc.Save()
        Write-Log "  [OK] Đã tạo biểu tượng trên Desktop: $lnkPath" "OK"
    } finally {
        if ($null -ne $wsh) {
            [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($wsh)
        }
    }
}

# ==============================================================================
# DIEM VAO CHINH
# ==============================================================================
try {
    $resolvedRoot = [System.IO.Path]::GetFullPath($ProjectRoot.TrimEnd('\', '/'))
    if (-not (Test-Path -LiteralPath (Join-Path $resolvedRoot "Cargo.toml") -PathType Leaf)) {
        throw "Không tìm thấy Cargo.toml tại thư mục dự án: $resolvedRoot"
    }

    if ([string]::IsNullOrWhiteSpace($LockFile)) {
        $LockFile = Join-Path $resolvedRoot "scripts\toolchain.lock.json"
    }

    $envRoot = Join-Path $resolvedRoot "env"
    $tmpDir  = Join-Path $envRoot "tmp"
    New-Item -ItemType Directory -Force -Path $envRoot, $tmpDir | Out-Null

    $script:LogPath = Join-Path $envRoot "install.log"
    Write-Log "============================================================" "INFO"
    Write-Log "Bắt đầu cài đặt môi trường portable cho Discord Lite" "INFO"
    Write-Log "Thư mục dự án     : $resolvedRoot" "INFO"
    Write-Log "Thư mục môi trường: $envRoot" "INFO"
    Write-Log "Dữ liệu người dùng: $env:LOCALAPPDATA\DiscordLite (giữ nguyên ở ổ C)" "INFO"
    Write-Log "============================================================" "INFO"

    $lock = Read-ToolchainLock -Path $LockFile

    # Co lap bien moi truong TRUOC khi chay bat ky trinh cai dat nao
    Set-IsolatedEnvironment -EnvRoot $envRoot

    Install-MinGW -EnvRoot $envRoot -MingwLock $lock.mingw
    Install-RustToolchain -EnvRoot $envRoot -Lock $lock
    Invoke-VerifyAndBuild -ProjectRoot $resolvedRoot -EnvRoot $envRoot -SkipBuild $SkipBuild.IsPresent
    New-DesktopShortcut -ProjectRoot $resolvedRoot

    # Ghi manifest nho de nguoi dung biet moi truong da cai phien ban gi
    $manifest = [ordered]@{
        installed_at  = (Get-Date).ToString("o")
        rust_version  = $lock.rust.version
        rust_host     = $lock.rust.host
        mingw_release = "$($lock.mingw.provider) $($lock.mingw.release_tag)"
        env_root      = $envRoot
        user_data_dir = (Join-Path $env:LOCALAPPDATA "DiscordLite")
    }
    $manifestPath = Join-Path $envRoot "manifest.json"
    $manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $manifestPath -Encoding UTF8

    Write-Log "============================================================" "OK"
    Write-Log "CÀI ĐẶT HOÀN TẤT! Toàn bộ môi trường đã nằm trong: $envRoot" "OK"
    Write-Log "Dữ liệu ứng dụng vẫn lưu riêng trên ổ C: $env:LOCALAPPDATA\DiscordLite" "OK"
    Write-Log "============================================================" "OK"
    exit 0
} catch {
    Write-Log "" "ERROR"
    Write-Log "[LỖI NGHIÊM TRỌNG] $($_.Exception.Message)" "ERROR"
    if ($script:LogPath) {
        Write-Log "Chi tiết nhật ký được lưu tại: $($script:LogPath)" "WARN"
    }
    exit 1
}
