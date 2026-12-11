@echo off
REM ============================================================================
REM chay.bat — Khoi chay Discord Lite su dung moi truong portable trong .\env\
REM Muc dich:
REM   Kich hoat bien moi truong cuc bo tu .\env\. Neu chua co file thuc thi
REM   target\release\discord-lite.exe thi tu dong bien dich truoc roi moi chay.
REM Ma thoat: 0 neu thanh cong, 1 neu chua cai moi truong hoac build loi.
REM ============================================================================
setlocal EnableExtensions
chcp 65001 >nul
title Discord Lite

set "PROJECT_ROOT=%~dp0"
if "%PROJECT_ROOT:~-1%"=="\" set "PROJECT_ROOT=%PROJECT_ROOT:~0,-1%"
set "ENV_DIR=%PROJECT_ROOT%\env"

if not exist "%ENV_DIR%\cargo\bin\cargo.exe" (
    echo [LỖI] Chưa cài đặt môi trường trong "%ENV_DIR%".
    echo Vui lòng nhấp đúp "cai_dat.bat" trước.
    pause
    exit /b 1
)

set "RUSTUP_HOME=%ENV_DIR%\rustup"
set "CARGO_HOME=%ENV_DIR%\cargo"
set "CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=%ENV_DIR%\mingw64\bin\gcc.exe"
set "CC_x86_64_pc_windows_gnu=%ENV_DIR%\mingw64\bin\gcc.exe"
set "CXX_x86_64_pc_windows_gnu=%ENV_DIR%\mingw64\bin\g++.exe"
set "AR_x86_64_pc_windows_gnu=%ENV_DIR%\mingw64\bin\ar.exe"
set "PATH=%ENV_DIR%\cargo\bin;%ENV_DIR%\mingw64\bin;%SystemRoot%\System32;%SystemRoot%;%SystemRoot%\System32\Wbem"
REM Khong ghi de LOCALAPPDATA: du lieu dang nhap/cau hinh van giu nguyen tren o C

set "APP_EXE=%PROJECT_ROOT%\target\release\discord-native.exe"

if not exist "%APP_EXE%" (
    echo Chưa tìm thấy bản biên dịch, đang biên dịch Discord Native...
    pushd "%PROJECT_ROOT%"
    cargo build --release --bin discord-native
    set "BUILD_ERR=%ERRORLEVEL%"
    popd
    if not "%BUILD_ERR%"=="0" (
        echo [LỖI] Biên dịch thất bại - mã lỗi: %BUILD_ERR%.
        pause
        exit /b %BUILD_ERR%
    )
)

echo Đang mở Discord Native...
start "" "%APP_EXE%"
exit /b 0
