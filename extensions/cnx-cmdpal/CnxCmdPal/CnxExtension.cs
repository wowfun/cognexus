using System;
using System.Runtime.InteropServices;
using System.Threading;
using Microsoft.CommandPalette.Extensions;

namespace CnxCmdPal;

[ComVisible(true)]
[Guid("a4c91e73-8b54-4c6d-9f31-62e804c5d912")]
[ComDefaultInterface(typeof(IExtension))]
public sealed partial class CnxExtension : IExtension, IDisposable
{
    private readonly ManualResetEvent _extensionDisposedEvent;
    private readonly CnxCommandsProvider _provider = new();

    public CnxExtension(ManualResetEvent extensionDisposedEvent)
    {
        _extensionDisposedEvent = extensionDisposedEvent;
    }

    public object? GetProvider(ProviderType providerType)
    {
        return providerType switch
        {
            ProviderType.Commands => _provider,
            _ => null,
        };
    }

    public void Dispose()
    {
        _provider.Shutdown();
        _extensionDisposedEvent.Set();
    }
}
