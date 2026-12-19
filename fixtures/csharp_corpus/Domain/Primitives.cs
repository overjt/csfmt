#nullable enable
using System;
using System.Diagnostics;
using System.Globalization;

namespace Csfmt.Corpus.Domain;

/// <summary>
/// Represents the lifecycle state of a customer order.
/// </summary>
public enum OrderStatus : byte
{
    Draft = 0,
    Submitted = 1,
    Paid = 2,
    Fulfilled = 3,
    Cancelled = 4,
}

/// <summary>
/// Bit-flag capabilities enabled for a customer account.
/// </summary>
[Flags]
public enum AccountCapabilities
{
    None = 0,
    PriorityShipping = 1 << 0,
    VolumeDiscounts = 1 << 1,
    NetTerms = 1 << 2,
    BetaFeatures = 1 << 3,
    Enterprise = PriorityShipping | VolumeDiscounts | NetTerms,
}

/// <summary>
/// Strongly typed customer identifier.
/// </summary>
public readonly record struct CustomerId(Guid Value)
{
    public static CustomerId NewId() => new CustomerId(Guid.NewGuid());

    public override string ToString() => Value.ToString("N", CultureInfo.InvariantCulture);
}

/// <summary>
/// Strongly typed stock keeping unit validated on creation.
/// </summary>
[DebuggerDisplay("{Code}")]
public readonly record struct Sku
{
    public string Code { get; }

    public Sku(string code)
    {
        if (string.IsNullOrWhiteSpace(code))
        {
            throw new ArgumentException("SKU code must not be empty.", nameof(code));
        }

        Code = code.Trim().ToUpperInvariant();
    }

    public override string ToString() => Code;
}

/// <summary>
/// Immutable monetary amount paired with an ISO-4217 currency code.
/// </summary>
public readonly struct Money : IEquatable<Money>, IComparable<Money>
{
    public decimal Amount { get; }

    public string Currency { get; }

    public Money(decimal amount, string currency)
    {
        if (string.IsNullOrWhiteSpace(currency) || currency.Length != 3)
        {
            throw new ArgumentException("Currency must be a 3-letter ISO code.", nameof(currency));
        }

        Amount = Math.Round(amount, 2, MidpointRounding.ToEven);
        Currency = currency.ToUpperInvariant();
    }

    public static Money Zero(string currency = "USD") => new Money(0m, currency);

    public Money Scale(decimal factor) => new Money(Amount * factor, Currency);

    public static Money operator +(Money left, Money right)
    {
        EnsureSameCurrency(left, right);
        return new Money(left.Amount + right.Amount, left.Currency);
    }

    public static Money operator -(Money left, Money right)
    {
        EnsureSameCurrency(left, right);
        return new Money(left.Amount - right.Amount, left.Currency);
    }

    public static bool operator ==(Money left, Money right) => left.Equals(right);

    public static bool operator !=(Money left, Money right) => !left.Equals(right);

    public bool Equals(Money other) =>
        Amount == other.Amount && string.Equals(Currency, other.Currency, StringComparison.Ordinal);

    public override bool Equals(object? obj) => obj is Money other && Equals(other);

    public override int GetHashCode() => HashCode.Combine(Amount, Currency);

    public int CompareTo(Money other)
    {
        EnsureSameCurrency(this, other);
        return Amount.CompareTo(other.Amount);
    }

    public override string ToString() =>
        string.Format(CultureInfo.InvariantCulture, "{0:F2} {1}", Amount, Currency);

    private static void EnsureSameCurrency(Money left, Money right)
    {
        if (!string.Equals(left.Currency, right.Currency, StringComparison.Ordinal))
        {
            throw new InvalidOperationException($"Currency mismatch: {left.Currency} vs {right.Currency}.");
        }
    }
}
