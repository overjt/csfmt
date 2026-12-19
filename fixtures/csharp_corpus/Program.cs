#nullable enable
using System;
using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;
using Csfmt.Corpus.Domain;
using Csfmt.Corpus.Extensions;
using Csfmt.Corpus.Formatting;
using Csfmt.Corpus.Infrastructure;
using Csfmt.Corpus.Services;

namespace Csfmt.Corpus;

/// <summary>
/// Executable entry point exercising the realistic C# 13/14 corpus.
/// </summary>
public static class Program
{
    public static async Task<int> Main(string[] args)
    {
        var verbose = args.Length > 0 && string.Equals(args[0], "--verbose", StringComparison.OrdinalIgnoreCase);

        await using var repository = new InMemoryOrderRepository("CorpusStore");
        var engine = new PricingEngine([new VolumeDiscountPolicy()]);
        await using var processor = new AsyncOrderProcessor(repository, engine, maxConcurrency: 2);

        var customer = CustomerId.NewId();
        var order = OrderAggregate.CreateNew(customer, "USD");
        order.AddLines(
            [
                new OrderLine(new Sku("  kb-mech-01 ".AsSpan().NormalizeCode()), "Mechanical Keyboard", 2, new Money(149.99m, "USD")),
                new OrderLine(new Sku("ms-ergo-02"), "Ergonomic Mouse", 3, new Money(79.50m, "USD")),
            ]);
        order.TransitionTo(OrderStatus.Submitted);
        order.TransitionTo(OrderStatus.Paid);

        var snapshot = order.ToSnapshot();
        await repository.SaveAsync(snapshot, CancellationToken.None).ConfigureAwait(false);

        var outcomes = new List<ProcessingOutcome>();
        await foreach (var outcome in processor.ProcessBatchAsync([snapshot.Id], AccountCapabilities.Enterprise))
        {
            outcomes.Add(outcome);
            if (verbose && outcome.Quote is { } quote)
            {
                Console.WriteLine(TemplateRenderer.RenderPlainReceipt(snapshot, quote));
                Console.WriteLine(TemplateRenderer.RenderJsonSummary(snapshot, quote));
            }
        }

        var allOrders = await repository.ListAllAsync().ConfigureAwait(false);
        var topCustomers = QueryAnalytics.TopCustomersByRevenue(allOrders, limit: 5);
        var skuCounts = QueryAnalytics.CountUnitsBySku(allOrders);
        var tags = QueryAnalytics.BuildPriorityTags(allOrders, threshold: 200m);
        var totalUnits = SequenceExtensions.CheckedSum(2, 3);
        var summary = PricingEngine.SummarizeQuantities([2, 3]);

        Console.WriteLine(
            $"Processed {outcomes.Count} order(s), {topCustomers.Count} top customer(s), {skuCounts.Count} SKU(s), {tags.Count} tag(s), units={totalUnits}, shape={summary}");

        return outcomes.Count == 1 && outcomes[0].Succeeded ? 0 : 1;
    }
}
