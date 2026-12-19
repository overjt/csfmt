#nullable enable
using System;
using System.Collections.Generic;
using System.Linq;
using Csfmt.Corpus.Domain;
using Csfmt.Corpus.Extensions;

namespace Csfmt.Corpus.Services;

/// <summary>
/// Summary projection for customer revenue analytics.
/// </summary>
public sealed record CustomerRevenueSummary(
    CustomerId CustomerId,
    int OrderCount,
    int TotalUnits,
    decimal TotalRevenue);

/// <summary>
/// Demonstrates both LINQ query syntax and fluent method chains over domain snapshots.
/// </summary>
public static class QueryAnalytics
{
    public static IReadOnlyList<CustomerRevenueSummary> TopCustomersByRevenue(
        IEnumerable<OrderSnapshot> orders,
        int limit)
    {
        var query =
            from order in orders
            where order.Status == OrderStatus.Paid || order.Status == OrderStatus.Fulfilled
            let revenue = order.Subtotal.Amount
            let units = order.Lines.Sum(line => line.Quantity)
            group (revenue, units) by order.CustomerId
            into customerGroup
            let totalRevenue = customerGroup.Sum(item => item.revenue)
            let totalUnits = customerGroup.Sum(item => item.units)
            orderby totalRevenue descending, totalUnits descending
            select new CustomerRevenueSummary(
                customerGroup.Key,
                customerGroup.Count(),
                totalUnits,
                totalRevenue);

        return [.. query.Take(Math.Max(0, limit))];
    }

    public static IReadOnlyDictionary<string, int> CountUnitsBySku(IEnumerable<OrderSnapshot> orders)
    {
        return orders
            .Where(o => o.Status != OrderStatus.Cancelled)
            .SelectMany(o => o.Lines)
            .GroupBy(line => line.Sku.Code, StringComparer.OrdinalIgnoreCase)
            .OrderByDescending(group => group.Sum(item => item.Quantity))
            .ToDictionary(
                group => group.Key,
                group => group.Sum(item => item.Quantity),
                StringComparer.OrdinalIgnoreCase);
    }

    public static IReadOnlyList<string> BuildPriorityTags(
        IEnumerable<OrderSnapshot> orders,
        decimal threshold)
    {
        var highValue = orders
            .Where(o => o.Subtotal.Amount >= threshold)
            .Select(o => $"HIGH:{o.Id:N}")
            .DistinctByKey(tag => tag);

        var draftTags = orders
            .Where(o => o.Status == OrderStatus.Draft)
            .Select(o => $"DRAFT:{o.Id:N}");

        return ["SUMMARY", .. highValue, .. draftTags];
    }
}
