using System.Globalization;

namespace Syrtis.Installer;

/// <summary>Minimal trilingual string table for the installer wizard. This
/// project is net48 and cannot reference TokenBar.Core's i18n (net10), so it
/// carries its own: every user-visible string as English, Traditional and
/// Simplified Chinese, picked once from <see cref="CultureInfo.CurrentUICulture"/>.
/// No resx, no satellite assemblies — mirrors the Chinese tag detection in
/// TokenBar.App's AppLanguage.Resolve.</summary>
internal static class Strings
{
    private static readonly bool IsChinese = DetectChinese(CultureInfo.CurrentUICulture.Name);
    private static readonly bool IsSimplified = DetectSimplified(CultureInfo.CurrentUICulture.Name);

    internal static bool DetectChinese(string tag) =>
        tag.StartsWith("zh-Hant", StringComparison.OrdinalIgnoreCase)
        || tag.StartsWith("zh-TW", StringComparison.OrdinalIgnoreCase)
        || tag.StartsWith("zh-HK", StringComparison.OrdinalIgnoreCase)
        || tag.StartsWith("zh-MO", StringComparison.OrdinalIgnoreCase);

    internal static bool DetectSimplified(string tag) =>
        tag.StartsWith("zh-Hans", StringComparison.OrdinalIgnoreCase)
        || tag.StartsWith("zh-CN", StringComparison.OrdinalIgnoreCase)
        || tag.StartsWith("zh-SG", StringComparison.OrdinalIgnoreCase);

    private static string T(string en, string hant, string hans) =>
        IsChinese ? hant : IsSimplified ? hans : en;

    // Command-line / no-UI errors.
    internal static string ErrorNoSetupPathArg => T(
        "Usage: Syrtis.Installer.exe <path-to-setup.exe>",
        "用法：Syrtis.Installer.exe <setup.exe 的路徑>",
        "用法：Syrtis.Installer.exe <setup.exe 的路径>");

    internal static string ErrorSetupNotFound(string path) => T(
        $"Setup file not found: {path}",
        $"找不到安裝檔：{path}",
        $"找不到安装文件：{path}");

    internal static string ErrorUnexpectedArg(string arg) => T(
        $"Unrecognised argument: {arg}\nUsage: Syrtis.Installer.exe [-s|--silent] <path-to-setup.exe>",
        $"無法辨識的參數：{arg}\n用法：Syrtis.Installer.exe [-s|--silent] <setup.exe 的路徑>",
        $"无法识别的参数：{arg}\n用法：Syrtis.Installer.exe [-s|--silent] <setup.exe 的路径>");

    /// <summary>A switch this wrapper does not support. Named separately from
    /// ErrorUnexpectedArg because after slice 1b this runs under Setup.exe's
    /// own filename, so the script that hits this is likely carrying Setup's
    /// options — and the useful thing to say is which switch was dropped, not
    /// that some token was surplus.</summary>
    internal static string ErrorUnsupportedSwitch(string arg) => T(
        $"This installer does not support {arg}.\nUsage: Syrtis.Installer.exe [-s|--silent] <path-to-setup.exe>",
        $"此安裝程式不支援 {arg}。\n用法：Syrtis.Installer.exe [-s|--silent] <setup.exe 的路徑>",
        $"此安装程序不支持 {arg}。\n用法：Syrtis.Installer.exe [-s|--silent] <setup.exe 的路径>");

    /// <summary>The embedded payload could not be written out — a full disk, an
    /// unwritable TEMP. Setup never ran, so this reports the same way a failed
    /// launch does.</summary>
    internal static string ErrorPayloadUnavailable(string reason) => T(
        $"The setup files could not be prepared.\n{reason}",
        $"無法準備安裝檔案。\n{reason}",
        $"无法准备安装文件。\n{reason}");

    internal static string ErrorSetupLaunchFailed(string path, string reason) => T(
        $"Could not start the setup file: {path}\n{reason}",
        $"無法啟動安裝檔：{path}\n{reason}",
        $"无法启动安装文件：{path}\n{reason}");

    // Window chrome.
    internal static string WindowTitle => T("Syrtis Setup", "Syrtis 安裝精靈", "Syrtis 安装向导");

    // Buttons.
    internal static string ButtonBack => T("< Back", "< 上一步", "< 上一步");
    internal static string ButtonNext => T("Next >", "下一步 >", "下一步 >");
    internal static string ButtonCancel => T("Cancel", "取消", "取消");
    internal static string ButtonFinish => T("Finish", "完成", "完成");
    internal static string ButtonBrowse => T("Browse…", "瀏覽…", "浏览…");

    // Page 1: Welcome.
    internal static string WelcomeHeading(string productName) => T(
        $"Welcome to {productName} Setup",
        $"歡迎使用 {productName} 安裝精靈",
        $"欢迎使用 {productName} 安装向导");
    internal static string WelcomeBody(string productName, string version) => T(
        $"This wizard will install {productName} version {version} on your computer.\n\nClick Next to continue.",
        $"此精靈將在您的電腦上安裝 {productName} 版本 {version}。\n\n按下一步繼續。",
        $"此向导将在您的电脑上安装 {productName} 版本 {version}。\n\n点击“下一步”继续。");

    // Page 2: Location.
    internal static string LocationHeading => T("Choose Install Location", "選擇安裝位置", "选择安装位置");
    internal static string LocationBody => T(
        "Setup will install Syrtis to the following folder. To install to this folder, click Next. To install to a different folder, click Browse.",
        "安裝程式將把 Syrtis 安裝到下列資料夾。若要安裝到此資料夾，請按下一步；若要選擇其他資料夾，請按瀏覽。",
        "安装程序将把 Syrtis 安装到下列文件夹。若要安装到此文件夹，请点击“下一步”；若要选择其他文件夹，请点击“浏览”。");
    internal static string LocationPerUserNotice => T(
        "This installs for the current user only and does not require administrator rights.",
        "此安裝僅適用於目前使用者，不需要系統管理員權限。",
        "此安装仅适用于当前用户，不需要管理员权限。");
    internal static string LocationInvalidPath => T(
        "Enter a valid absolute folder path.",
        "請輸入有效的絕對資料夾路徑。",
        "请输入有效的绝对文件夹路径。");
    internal static string BrowseDialogDescription => T(
        "Select the folder to install Syrtis into.",
        "選擇要安裝 Syrtis 的資料夾。",
        "选择要安装 Syrtis 的文件夹。");

    // Page 3: Installing.
    internal static string InstallingHeading => T("Installing", "安裝中", "安装中");
    internal static string InstallingStatus => T(
        "Please wait while Syrtis is being installed…",
        "請稍候，Syrtis 正在安裝中…",
        "请稍候，正在安装 Syrtis…");

    // Page 4: Done.
    internal static string DoneHeadingSuccess => T("Setup Complete", "安裝完成", "安装完成");
    internal static string DoneBodySuccess(string productName) => T(
        $"{productName} has been installed on your computer.",
        $"{productName} 已成功安裝到您的電腦。",
        $"{productName} 已成功安装到您的电脑。");
    internal static string DoneLaunchCheckbox(string productName) => T(
        $"Launch {productName}", $"啟動 {productName}", $"启动 {productName}");
    internal static string DoneHeadingFailure => T("Setup Failed", "安裝失敗", "安装失败");
    internal static string DoneBodyFailure(string productName, int exitCode, string logPath) => T(
        $"{productName} installation failed (exit code {exitCode}).\n\nSee the log file for details:\n{logPath}",
        $"{productName} 安裝失敗（結束代碼 {exitCode}）。\n\n詳情請參閱記錄檔：\n{logPath}",
        $"{productName} 安装失败（退出代码 {exitCode}）。\n\n详情请查看日志文件：\n{logPath}");

    /// <summary>Setup ran and failed, but wrote no log. Says so rather than
    /// naming a path that is absent or left over from an unrelated run.</summary>
    internal static string DoneBodyFailureNoLog(string productName, int exitCode) => T(
        $"{productName} installation failed (exit code {exitCode}).\n\nNo log file was written.",
        $"{productName} 安裝失敗（結束代碼 {exitCode}）。\n\n沒有產生記錄檔。",
        $"{productName} 安装失败（退出代码 {exitCode}）。\n\n没有生成日志文件。");

    /// <summary>Setup could not be started at all. There is no exit code worth
    /// showing and no log, so this shows the reason instead.</summary>
    internal static string DoneBodyLaunchFailed(string productName, string reason) => T(
        $"The {productName} setup file could not be started.\n\n{reason}",
        $"無法啟動 {productName} 的安裝檔。\n\n{reason}",
        $"无法启动 {productName} 的安装文件。\n\n{reason}");
}
