#nullable enable
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Csfmt.Corpus.Domain;

namespace Csfmt.Corpus.Infrastructure;

/// <summary>
/// Thread-safe in-memory repository implementing multiple interfaces and using C# 13 <see cref="Lock"/>.
/// </summary>
public sealed class InMemoryOrderRepository(string providerName = "InMemoryOrders")
    : IRepository<OrderSnapshot, Guid>, ISnapshotProvider
{
    private readonly ConcurrentDictionary<Guid, OrderSnapshot> _store = new ConcurrentDictionary<Guid, OrderSnapshot>();
    private readonly Lock _metricsLock = new Lock();
    private long _reads;
    private long _writes;
    private bool _disposed;

    public string ProviderName { get; } = providerName;

    public int Count => _store.Count;

    public OrderSnapshot? this[Guid id] => _store.TryGetValue(id, out var snapshot) ? snapshot : null;

    public ValueTask<OrderSnapshot?> FindByIdAsync(Guid id, CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        ThrowIfDisposed();

        lock (_metricsLock)
        {
            _reads++;
        }

        return ValueTask.FromResult(_store.TryGetValue(id, out var snapshot) ? snapshot : null);
    }

    public Task<IReadOnlyList<OrderSnapshot>> ListAllAsync(CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        ThrowIfDisposed();

        lock (_metricsLock)
        {
            _reads++;
        }

        IReadOnlyList<OrderSnapshot> items = [.. _store.Values.OrderBy(o => o.CreatedAtUtc)];
        return Task.FromResult(items);
    }

    public Task SaveAsync(OrderSnapshot entity, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(entity);
        cancellationToken.ThrowIfCancellationRequested();
        ThrowIfDisposed();

        _store[entity.Id] = entity;

        lock (_metricsLock)
        {
            _writes++;
        }

        return Task.CompletedTask;
    }

    public Task<bool> DeleteAsync(Guid id, CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        ThrowIfDisposed();

        var removed = _store.TryRemove(id, out _);
        if (removed)
        {
            lock (_metricsLock)
            {
                _writes++;
            }
        }

        return Task.FromResult(removed);
    }

    public IReadOnlyDictionary<string, object> CaptureSnapshot()
    {
        long reads;
        long writes;
        lock (_metricsLock)
        {
            reads = _reads;
            writes = _writes;
        }

        return new Dictionary<string, object>
        {
            ["provider"] = ProviderName,
            ["count"] = _store.Count,
            ["reads"] = reads,
            ["writes"] = writes,
            ["entityType"] = typeof(OrderSnapshot).Name,
        };
    }

    public ValueTask DisposeAsync()
    {
        _disposed = true;
        _store.Clear();
        return ValueTask.CompletedTask;
    }

    private void ThrowIfDisposed()
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
    }
}
