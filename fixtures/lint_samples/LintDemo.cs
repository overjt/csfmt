using System;
using System.Threading;
using System.Threading.Tasks;
using System;

namespace Csfmt.LintSamples;

/// <summary>
/// Deliberately contains syntactic anti-patterns to exercise `csfmt lint` and `csfmt lint --fix`.
/// </summary>
public class LintDemo
{
    public int MutableCounter;

    ~LintDemo()
    {
    }

    public async void FireAndForgetAsync()
    {
        Thread.Sleep(50);
        await Task.Delay(10);
    }

    public string FormatTimestamp(int count, Task<int> pending)
    {
        var now = DateTime.Now;
        var value = pending.Result;
        GC.Collect();

        try
        {
            if (count < 0)
            {
                goto done;
            }
        }
        catch (InvalidOperationException ex)
        {
            throw ex;
        }

        try
        {
            checked
            {
                count++;
            }
        }
        catch (OverflowException)
        {
        }

        ;
    done:
        return $"now={now} count={count.ToString()} value={value}";
    }
}
