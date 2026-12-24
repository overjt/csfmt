
using System.Collections.Generic;
class Program
{
    public void FixMyType()
    {
        _ = new List<int>() is
        {
            Count: { },
        };
    }
}