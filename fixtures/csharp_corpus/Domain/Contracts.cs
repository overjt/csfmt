#nullable enable
using System;
using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;

namespace Csfmt.Corpus.Domain;

/// <summary>
/// Base marker contract for entities with a strongly typed identifier.
/// </summary>
public interface IEntity<out TId>
    where TId : notnull
{
    TId Id { get; }

    DateTimeOffset CreatedAtUtc { get; }
}

/// <summary>
/// Read-only repository contract supporting lookup and enumeration.
/// </summary>
public interface IReadOnlyRepository<TEntity, in TId>
    where TEntity : class, IEntity<TId>
    where TId : notnull
{
    ValueTask<TEntity?> FindByIdAsync(TId id, CancellationToken cancellationToken = default);

    Task<IReadOnlyList<TEntity>> ListAllAsync(CancellationToken cancellationToken = default);
}

/// <summary>
/// Writable repository contract combining read access with persistence and async disposal.
/// </summary>
public interface IRepository<TEntity, TId> : IReadOnlyRepository<TEntity, TId>, IAsyncDisposable
    where TEntity : class, IEntity<TId>
    where TId : notnull
{
    Task SaveAsync(TEntity entity, CancellationToken cancellationToken = default);

    Task<bool> DeleteAsync(TId id, CancellationToken cancellationToken = default);
}

/// <summary>
/// Produces point-in-time diagnostic snapshots for telemetry.
/// </summary>
public interface ISnapshotProvider
{
    string ProviderName { get; }

    IReadOnlyDictionary<string, object> CaptureSnapshot();
}

/// <summary>
/// Delegate raised when an order transitions between lifecycle states.
/// </summary>
public delegate void OrderStatusChangedHandler(Guid orderId, OrderStatus previous, OrderStatus current);

/// <summary>
/// Strategy interface for applying promotional pricing rules.
/// </summary>
public interface IDiscountPolicy
{
    string Name { get; }

    Money EvaluateDiscount(OrderSnapshot order, AccountCapabilities capabilities);
}
