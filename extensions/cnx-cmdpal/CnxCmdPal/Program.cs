using System;
using System.Diagnostics;
using System.Threading;
using Microsoft.CommandPalette.Extensions;
using Shmuelie.WinRTServer;
using Shmuelie.WinRTServer.CsWinRT;

namespace CnxCmdPal;

public static class Program
{
    [MTAThread]
    public static int Main(string[] args)
    {
        if (args.Length > 0 && args[0] == "-RegisterProcessAsComServer")
        {
            using ManualResetEvent extensionDisposedEvent = new(false);
            ComServer server = new();
            CnxExtension extensionInstance = new(extensionDisposedEvent);
            server.RegisterClass<CnxExtension, IExtension>(() => extensionInstance);
            server.Start();
            extensionDisposedEvent.WaitOne();
            server.Stop();
            server.UnsafeDispose();
            return 0;
        }

        try
        {
            Process.Start(new ProcessStartInfo("x-cmdpal://") { UseShellExecute = true });
            return 0;
        }
        catch (Exception ex)
        {
            Console.Error.WriteLine(
                $"Failed to launch PowerToys Command Palette (x-cmdpal://): {ex.Message}");
            return 1;
        }
    }
}
