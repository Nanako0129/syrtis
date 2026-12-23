using System.Runtime.InteropServices;

namespace TokenBar.Interop;

// The Factory API key behind the Droid quota card (ctb.h tb_factory_key_*).
internal static partial class NativeMethods
{
    [LibraryImport(Lib)]
    internal static partial nint tb_factory_key_status();

    [LibraryImport(Lib, StringMarshalling = StringMarshalling.Utf8)]
    internal static partial nint tb_factory_key_store(string key);

    [LibraryImport(Lib)]
    internal static partial nint tb_factory_key_remove();
}

public sealed record FactoryKeyStatusResult(string Status);

public sealed record FactoryKeyStored(bool Stored);

public sealed record FactoryKeyRemoved(bool Removed);

/// <summary>The stored Factory API key. The key goes in through
/// <see cref="Store"/> and never comes back out. Each call blocks for at most
/// 10 s: call off the UI thread. A failure throws <see cref="TbCoreException"/>
/// carrying a fixed code.</summary>
public static class FactoryKeyNative
{
    /// <summary><c>present</c>, <c>absent</c> or <c>unreadable</c>.</summary>
    public static string Status() =>
        TbCore.Unwrap<FactoryKeyStatusResult>(NativeMethods.tb_factory_key_status()).Status;

    public static void Store(string key) =>
        TbCore.Unwrap<FactoryKeyStored>(NativeMethods.tb_factory_key_store(key));

    public static void Remove() =>
        TbCore.Unwrap<FactoryKeyRemoved>(NativeMethods.tb_factory_key_remove());
}
