#nullable enable
using System;
using System.Collections.Generic;
using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;
using Csfmt.Corpus.Domain;

namespace Csfmt.Corpus.Services;

/// <summary>
/// Outcome produced after asynchronously processing an order.
/// </summary>
public sealed record ProcessingOutcome(Guid OrderId, bool Succeeded, PriceQuote? Quote, string Message);

/// <summary>
/// Asynchronous batch order processor with bounded concurrency and streaming results.
/// </summary>
public sealed class AsyncOrderProcessor : IAsyncDisposable
{
    private readonly IRepository<OrderSnapshot, Guid> _repository;
    private readonly PricingEngine _pricingEngine;
    private readonly SemaphoreSlim _gate;

    public AsyncOrderProcessor(
        IRepository<OrderSnapshot, Guid> repository,
        PricingEngine pricingEngine,
        int maxConcurrency = 4)
    {
        if (maxConcurrency <= 0)
        {
            throw new ArgumentOutOfRangeException(nameof(maxConcurrency));
        }

        _repository = repository;
        _pricingEngine = pricingEngine;
        _gate = new SemaphoreSlim(maxConcurrency, maxConcurrency);
    }

    public async ValueTask<ProcessingOutcome> ProcessSingleAsync(
        Guid orderId,
        AccountCapabilities capabilities,
        CancellationToken cancellationToken = default)
    {
        await _gate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            var snapshot = await _repository.FindByIdAsync(orderId, cancellationToken).ConfigureAwait(false);
            if (snapshot is null)
            {
                return new ProcessingOutcome(orderId, false, null, "Order not found");
            }

            if (snapshot.Lines.Count == 0)
            {
                return new ProcessingOutcome(orderId, false, null, "Order has no lines");
            }

            var quote = _pricingEngine.ComputeQuote(snapshot, capabilities);
            await Task.Yield();
            return new ProcessingOutcome(orderId, true, quote, $"Quoted {quote.Total}");
        }
        catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
        {
            throw;
        }
        catch (InvalidOperationException ex)
        {
            return new ProcessingOutcome(orderId, false, null, ex.Message);
        }
        finally
        {
            _gate.Release();
        }
    }

    public async IAsyncEnumerable<ProcessingOutcome> ProcessBatchAsync(
        IEnumerable<Guid> orderIds,
        AccountCapabilities capabilities,
        [EnumeratorCancellation] CancellationToken cancellationToken = default)
    {
        foreach (var orderId in orderIds)
        {
            cancellationToken.ThrowIfCancellationRequested();
            var outcome = await ProcessSingleAsync(orderId, capabilities, cancellationToken).ConfigureAwait(false);
            yield return outcome;
        }
    }

    public ValueTask DisposeAsync()
    {
        _gate.Dispose();
        return ValueTask.CompletedTask;
    }
}
