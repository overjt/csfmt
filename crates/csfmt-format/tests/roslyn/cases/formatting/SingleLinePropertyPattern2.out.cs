
using System.Collections.Generic;
class Program
{
    public void FixMyType(object o)
    {
        _ = o is List<int> { Count: { } };
    }
}