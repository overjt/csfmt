#nullable enable
using System.Collections.Generic;
using Csfmt.Corpus.Domain;

namespace Csfmt.Corpus.Services;

/// <summary>
/// Calculated pricing breakdown for an order snapshot.
/// </summary>
public readonly record struct PriceQuote(
    Money Subtotal,
    Money Discount,
    Money Shipping,
    Money Total,
    string TierLabel);

/// <summary>
/// Evaluates tiered discounts and shipping rules using modern C# pattern matching.
/// </summary>
public sealed class PricingEngine
{
    private readonly List<IDiscountPolicy> _policies;

    public PricingEngine(IEnumerable<IDiscountPolicy> policies)
    {
        _policies = [.. policies];
    }

    #region Quote Calculation

    public PriceQuote ComputeQuote(OrderSnapshot order, AccountCapabilities capabilities)
    {
        var subtotal = order.Subtotal;
        var discount = Money.Zero(order.Currency);

        foreach (var policy in _policies)
        {
            var candidate = policy.EvaluateDiscount(order, capabilities);
            if (candidate.Amount > discount.Amount)
            {
                discount = candidate;
            }
        }

        if (discount.Amount > subtotal.Amount)
        {
            discount = subtotal;
        }

        var shipping = ComputeShipping(order, capabilities, subtotal - discount);
        var total = subtotal - discount + shipping;
        var tier = ClassifyTier(order, capabilities, total);

        return new PriceQuote(subtotal, discount, shipping, total, tier);
    }

    public static string DescribeEvent(OrderEvent domainEvent) => domainEvent switch
    {
        OrderCreatedEvent { CustomerId: var customer } => $"Created for {customer}",
        OrderLineAddedEvent { Line: { Sku: var sku, Quantity: > 10 and var qty } } =>
            $"Bulk line added: {sku} x{qty}",
        OrderLineAddedEvent { Line: var line } => $"Line added: {line.Sku} x{line.Quantity}",
        OrderStatusTransitionedEvent { From: OrderStatus.Draft, To: OrderStatus.Submitted } =>
            "Order submitted",
        OrderStatusTransitionedEvent { To: OrderStatus.Cancelled } => "Order cancelled",
        OrderStatusTransitionedEvent { From: var from, To: var to } => $"Transitioned {from} -> {to}",
        _ => "Unknown order event",
    };

    public static string SummarizeQuantities(int[] quantities) => quantities switch
    {
        [] => "empty",
        [var only] => $"single({only})",
        [var first, var second] => $"pair({first},{second})",
        [var first, .. var middle, var last] => $"batch({first}..{middle.Length}..{last})",
    };

    #endregion

    private static Money ComputeShipping(
        OrderSnapshot order,
        AccountCapabilities capabilities,
        Money netSubtotal)
    {
        if (capabilities.HasFlag(AccountCapabilities.PriorityShipping) && netSubtotal.Amount >= 100m)
        {
            return Money.Zero(order.Currency);
        }

        decimal fee = netSubtotal.Amount switch
        {
            <= 0m => 0m,
            < 50m => 12.50m,
            >= 50m and < 200m => 6.00m,
            _ => 0m,
        };

        return new Money(fee, order.Currency);
    }

    private static string ClassifyTier(
        OrderSnapshot order,
        AccountCapabilities capabilities,
        Money total)
    {
        return (order.Status, capabilities.HasFlag(AccountCapabilities.Enterprise), total.Amount) switch
        {
            (OrderStatus.Cancelled, _, _) => "void",
            (_, true, >= 500m) => "enterprise-gold",
            (_, true, _) => "enterprise-standard",
            (_, false, >= 250m) => "retail-plus",
            _ => "retail-standard",
        };
    }
}

/// <summary>
/// Built-in volume discount policy for enterprise or high-value orders.
/// </summary>
public sealed class VolumeDiscountPolicy : IDiscountPolicy
{
    public string Name => "VolumeDiscount";

    public Money EvaluateDiscount(OrderSnapshot order, AccountCapabilities capabilities)
    {
        var subtotal = order.Subtotal;
        decimal rate = ComputeRate(subtotal.Amount, capabilities);
        return subtotal.Scale(rate);

        static decimal ComputeRate(decimal amount, AccountCapabilities caps)
        {
            if (!caps.HasFlag(AccountCapabilities.VolumeDiscounts))
            {
                return amount >= 500m ? 0.05m : 0m;
            }

            return amount switch
            {
                >= 1000m => 0.15m,
                >= 500m => 0.10m,
                >= 200m => 0.05m,
                _ => 0m,
            };
        }
    }
}
