@echo off
REM ============================================================================
REM mo_env.bat — Mo cua so dong lenh CMD da nap san moi truong .\env\
REM Muc dich:
REM   Cho phep lap trinh vien chay cargo, rustc, rustup, gcc cuc bo trong .\env\
REM   ma khong anh huong den bien moi truong he thong.
REM ============================================================================
chcp 65001 >nul
title Discord Lite - Môi trường dòng lệnh (env\)

set "PROJECT_ROOT=%~dp0"
if "%PROJECT_ROOT:~-1%"=="\" set "PROJECT_ROOT=%PROJECT_ROOT:~0,-1%"
set "ENV_DIR=%PROJECT_ROOT%\env"

if not exist "%ENV_DIR%\cargo\bin\cargo.exe" (
    echo [LỖI] Chưa tìm thấy môi trường tại "%ENV_DIR%".
    echo Vui lòng chạy "cai_dat.bat" trước.
    pause
    exit /b 1
)

set "RUSTUP_HOME=%ENV_DIR%\rustup"
set "CARGO_HOME=%ENV_DIR%\cargo"
REM w64devkit khong co libgcc_eh.a: bat link-self-contained=yes de rustc dung linker & libgcc_eh.a tich hop
set "CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="
set "RUSTFLAGS=-C link-self-contained=yes"
set "CC_x86_64_pc_windows_gnu=%ENV_DIR%\mingw64\bin\gcc.exe"
set "CXX_x86_64_pc_windows_gnu=%ENV_DIR%\mingw64\bin\g++.exe"
set "AR_x86_64_pc_windows_gnu=%ENV_DIR%\mingw64\bin\ar.exe"
set "PATH=%ENV_DIR%\cargo\bin;%ENV_DIR%\mingw64\bin;%SystemRoot%\System32;%SystemRoot%;%SystemRoot%\System32\Wbem;%SystemRoot%\System32\WindowsPowerShell\v1.0"

cd /d "%PROJECT_ROOT%"
echo ============================================================
echo  Đã kích hoạt môi trường portable Discord Lite (.\env\)
echo ============================================================
rustc --version
cargo --version
gcc --version | findstr /r "gcc"
echo.
echo Các lệnh gợi ý:
echo   cargo check
echo   cargo clippy -- -D warnings
echo   cargo build --release
echo ============================================================
cmd /k
