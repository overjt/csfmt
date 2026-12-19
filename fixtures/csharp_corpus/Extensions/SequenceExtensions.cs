#nullable enable
using System;
using System.Collections.Generic;

namespace Csfmt.Corpus.Extensions;

/// <summary>
/// Generic collection and span extension utilities (including C# 13 <c>params ReadOnlySpan&lt;T&gt;</c>).
/// </summary>
public static class SequenceExtensions
{
    /// <summary>
    /// Yields distinct elements according to a projected key while preserving encounter order.
    /// </summary>
    public static IEnumerable<TSource> DistinctByKey<TSource, TKey>(
        this IEnumerable<TSource> source,
        Func<TSource, TKey> keySelector,
        IEqualityComparer<TKey>? comparer = null)
    {
        ArgumentNullException.ThrowIfNull(source);
        ArgumentNullException.ThrowIfNull(keySelector);

        var seen = new HashSet<TKey>(comparer);
        foreach (var item in source)
        {
            if (seen.Add(keySelector(item)))
            {
                yield return item;
            }
        }
    }

    /// <summary>
    /// Splits a sequence into fixed-size batches.
    /// </summary>
    public static IEnumerable<IReadOnlyList<T>> Batch<T>(this IEnumerable<T> source, int size)
    {
        ArgumentNullException.ThrowIfNull(source);
        if (size <= 0)
        {
            throw new ArgumentOutOfRangeException(nameof(size), "Batch size must be positive.");
        }

        var buffer = new List<T>(size);
        foreach (var item in source)
        {
            buffer.Add(item);
            if (buffer.Count == size)
            {
                yield return [.. buffer];
                buffer.Clear();
            }
        }

        if (buffer.Count > 0)
        {
            yield return [.. buffer];
        }
    }

    /// <summary>
    /// Computes the checked sum of a span of integers using C# 13 params collections.
    /// </summary>
    public static int CheckedSum(params ReadOnlySpan<int> values)
    {
        var total = 0;
        foreach (var value in values)
        {
            total = checked(total + value);
        }

        return total;
    }

    /// <summary>
    /// Normalizes a raw SKU prefix by trimming whitespace and uppercasing.
    /// </summary>
    public static string NormalizeCode(this ReadOnlySpan<char> input)
    {
        var trimmed = input.Trim();
        if (trimmed.IsEmpty)
        {
            return string.Empty;
        }

        return trimmed.ToString().ToUpperInvariant();
    }
}
