#nullable enable
using System;
using System.Collections.Generic;
using System.Linq;

namespace Csfmt.Corpus.Domain;

/// <summary>
/// Single line item within a customer order.
/// </summary>
public sealed record OrderLine(Sku Sku, string Description, int Quantity, Money UnitPrice)
{
    public Money LineTotal => UnitPrice.Scale(Quantity);
}

/// <summary>
/// Discriminated hierarchy of domain events emitted by orders.
/// </summary>
public abstract record OrderEvent(Guid OrderId, DateTimeOffset OccurredAtUtc);

public sealed record OrderCreatedEvent(Guid OrderId, CustomerId CustomerId, DateTimeOffset OccurredAtUtc)
    : OrderEvent(OrderId, OccurredAtUtc);

public sealed record OrderLineAddedEvent(Guid OrderId, OrderLine Line, DateTimeOffset OccurredAtUtc)
    : OrderEvent(OrderId, OccurredAtUtc);

public sealed record OrderStatusTransitionedEvent(
    Guid OrderId,
    OrderStatus From,
    OrderStatus To,
    DateTimeOffset OccurredAtUtc)
    : OrderEvent(OrderId, OccurredAtUtc);

/// <summary>
/// Immutable snapshot view of an order used by pricing and reporting pipelines.
/// </summary>
public sealed record OrderSnapshot : IEntity<Guid>
{
    public required Guid Id { get; init; }

    public required CustomerId CustomerId { get; init; }

    public required OrderStatus Status { get; init; }

    public required DateTimeOffset CreatedAtUtc { get; init; }

    public required string Currency { get; init; }

    public required IReadOnlyList<OrderLine> Lines { get; init; }

    public Money Subtotal => Lines.Aggregate(Money.Zero(Currency), (acc, line) => acc + line.LineTotal);
}

/// <summary>
/// Mutable order aggregate built with a C# 12+ primary constructor.
/// </summary>
public sealed class OrderAggregate(Guid id, CustomerId customerId, string currency = "USD") : IEntity<Guid>
{
    private readonly List<OrderLine> _lines = [];
    private readonly List<OrderEvent> _events = [];

    public Guid Id { get; } = id;

    public CustomerId CustomerId { get; } = customerId;

    public string Currency { get; } = currency.ToUpperInvariant();

    public OrderStatus Status { get; private set; } = OrderStatus.Draft;

    public DateTimeOffset CreatedAtUtc { get; } = DateTimeOffset.UtcNow;

    public IReadOnlyList<OrderLine> Lines => _lines;

    public IReadOnlyList<OrderEvent> UncommittedEvents => _events;

    public event OrderStatusChangedHandler? StatusChanged;

    public void AddLine(OrderLine line)
    {
        if (Status != OrderStatus.Draft)
        {
            throw new InvalidOperationException($"Cannot modify order in status {Status}.");
        }

        if (line.Quantity <= 0)
        {
            throw new ArgumentOutOfRangeException(nameof(line), "Quantity must be positive.");
        }

        _lines.Add(line);
        _events.Add(new OrderLineAddedEvent(Id, line, DateTimeOffset.UtcNow));
    }

    public void AddLines(IEnumerable<OrderLine> lines)
    {
        foreach (var line in lines)
        {
            AddLine(line);
        }
    }

    public void TransitionTo(OrderStatus nextStatus)
    {
        var allowed = (Status, nextStatus) switch
        {
            (OrderStatus.Draft, OrderStatus.Submitted) => _lines.Count > 0,
            (OrderStatus.Submitted, OrderStatus.Paid) => true,
            (OrderStatus.Paid, OrderStatus.Fulfilled) => true,
            (OrderStatus.Draft or OrderStatus.Submitted, OrderStatus.Cancelled) => true,
            _ => false,
        };

        if (!allowed)
        {
            throw new InvalidOperationException($"Invalid transition from {Status} to {nextStatus}.");
        }

        var previous = Status;
        Status = nextStatus;
        _events.Add(new OrderStatusTransitionedEvent(Id, previous, nextStatus, DateTimeOffset.UtcNow));
        StatusChanged?.Invoke(Id, previous, nextStatus);
    }

    public OrderSnapshot ToSnapshot()
    {
        OrderLine[] copied = [.. _lines];
        return new OrderSnapshot
        {
            Id = Id,
            CustomerId = CustomerId,
            Status = Status,
            CreatedAtUtc = CreatedAtUtc,
            Currency = Currency,
            Lines = copied,
        };
    }

    public static OrderAggregate CreateNew(CustomerId customerId, string currency = "USD")
    {
        var aggregate = new OrderAggregate(Guid.NewGuid(), customerId, currency);
        aggregate._events.Add(new OrderCreatedEvent(aggregate.Id, customerId, aggregate.CreatedAtUtc));
        return aggregate;
    }
}
