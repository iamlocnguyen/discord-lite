@echo off
REM ============================================================================
REM cai_dat.bat — Bo cai dat moi truong portable 1-click cho Discord Lite
REM Muc dich:
REM   Cai dat toan bo MinGW-w64 + Rustup + Rust toolchain + thu vien du an
REM   vao duy nhat thu muc .\env\ (khong can quyen Admin, khong sua System PATH).
REM Tham so tuy chon:
REM   --skip-build : Chi cai moi truong va tai crate (bo qua cargo build --release)
REM   --no-pause   : Khong dung cua so khi ket thuc (dung cho tu dong hoa)
REM Ma thoat: 0 neu thanh cong, 1 neu co loi.
REM ============================================================================
setlocal EnableExtensions
chcp 65001 >nul
title Discord Lite - Cài đặt môi trường

set "PROJECT_ROOT=%~dp0"
if "%PROJECT_ROOT:~-1%"=="\" set "PROJECT_ROOT=%PROJECT_ROOT:~0,-1%"

set "PS_ARGS="
set "DO_PAUSE=1"
:parse_args
if "%~1"=="" goto :done_args
if /i "%~1"=="--skip-build" set "PS_ARGS=%PS_ARGS% -SkipBuild"
if /i "%~1"=="--no-pause" set "DO_PAUSE=0"
shift
goto :parse_args
:done_args

echo.
echo ============================================================
echo        DISCORD LITE - CÀI ĐẶT MÔI TRƯỜNG PORTABLE
echo ============================================================
echo  Toàn bộ công cụ sẽ được cài gọn vào 1 thư mục duy nhất:
echo    "%PROJECT_ROOT%\env"
echo.
echo  - Không cần quyền Administrator
echo  - Không thay đổi System PATH / User PATH
echo  - Không đụng tới %%USERPROFILE%%\.cargo hay .rustup
echo  - Dữ liệu người dùng (đăng nhập, cấu hình) vẫn lưu riêng trên ổ C:
echo      "%LOCALAPPDATA%\DiscordLite"
echo ============================================================
echo.

if not exist "%PROJECT_ROOT%\scripts\install.ps1" (
    echo [LỖI] Không tìm thấy file "%PROJECT_ROOT%\scripts\install.ps1".
    echo Vui lòng kiểm tra lại toàn bộ mã nguồn dự án.
    if "%DO_PAUSE%"=="1" pause
    exit /b 1
)

powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%PROJECT_ROOT%\scripts\install.ps1" -ProjectRoot "%PROJECT_ROOT%" %PS_ARGS%
set "EXIT_CODE=%ERRORLEVEL%"

if not "%EXIT_CODE%"=="0" (
    echo.
    echo [THẤT BẠI] Quá trình cài đặt gặp lỗi - mã lỗi: %EXIT_CODE%.
    echo Vui lòng xem chi tiết nhật ký tại: "%PROJECT_ROOT%\env\install.log"
    echo.
    if "%DO_PAUSE%"=="1" pause
    exit /b %EXIT_CODE%
)

echo.
echo Bạn có thể:
echo   - Nhấp đúp biểu tượng "Discord Lite" trên màn hình Desktop để mở ứng dụng
echo   - Nhấp đúp "mo_env.bat" để mở cửa sổ lệnh có sẵn môi trường env\
echo.
if "%DO_PAUSE%"=="1" pause
exit /b 0
