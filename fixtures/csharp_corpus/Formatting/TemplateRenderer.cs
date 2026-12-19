#nullable enable
using System;
using System.Globalization;
using System.Text;
using Csfmt.Corpus.Domain;
using Csfmt.Corpus.Services;

namespace Csfmt.Corpus.Formatting;

/// <summary>
/// Renders invoice reports using raw string literals, verbatim strings, and preprocessor directives.
/// </summary>
public static class TemplateRenderer
{
    private const string JsonSchemaHeader = """
        {
          "schema": "csfmt.corpus.invoice/v1",
          "encoding": "utf-8",
          "strict": true
        }
        """;

    private const string VerbatimBanner = @"C:\Invoices\Templates\Default\Header.txt";

    public static string RenderJsonSummary(OrderSnapshot order, PriceQuote quote)
    {
        var orderId = order.Id.ToString("D", CultureInfo.InvariantCulture);
        var subtotal = quote.Subtotal.Amount.ToString("F2", CultureInfo.InvariantCulture);
        var discount = quote.Discount.Amount.ToString("F2", CultureInfo.InvariantCulture);
        var shipping = quote.Shipping.Amount.ToString("F2", CultureInfo.InvariantCulture);
        var total = quote.Total.Amount.ToString("F2", CultureInfo.InvariantCulture);

        return $$"""
            {
              "orderId": "{{orderId}}",
              "status": "{{order.Status}}",
              "tier": "{{quote.TierLabel}}",
              "currency": "{{order.Currency}}",
              "subtotal": {{subtotal}},
              "discount": {{discount}},
              "shipping": {{shipping}},
              "total": {{total}}
            }
            """;
    }

    public static string RenderPlainReceipt(OrderSnapshot order, PriceQuote quote)
    {
        var sb = new StringBuilder();
        sb.AppendLine($@"Template: {VerbatimBanner}");
        sb.AppendLine($"Order:    {order.Id:N} ({order.Status})");
        sb.AppendLine($"Lines:    {order.Lines.Count}");

        for (var i = 0; i < order.Lines.Count; i++)
        {
            var line = order.Lines[i];
            sb.AppendLine($"  [{i + 1}] {line.Sku} - {line.Description} x{line.Quantity} = {line.LineTotal}");
        }

        sb.AppendLine($"Subtotal: {quote.Subtotal}");
        sb.AppendLine($"Discount: -{quote.Discount}");
        sb.AppendLine($"Shipping: {quote.Shipping}");
        sb.AppendLine($"Total:    {quote.Total} [{quote.TierLabel}]");

#if DEBUG
        sb.AppendLine($"Schema:   {JsonSchemaHeader.Length} bytes (DEBUG)");
#else
        sb.AppendLine($"Schema:   {JsonSchemaHeader.Length} bytes (RELEASE)");
#endif

        return sb.ToString();
    }

    [Obsolete("Use RenderJsonSummary instead.")]
    public static string RenderLegacyLine(OrderSnapshot order) =>
        $"{order.Id:N}|{order.Status}|{order.Subtotal}";
}
