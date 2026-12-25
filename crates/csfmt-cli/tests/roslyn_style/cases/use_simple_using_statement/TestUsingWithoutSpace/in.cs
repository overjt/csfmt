using System;
using System.Collections.Generic;

public class Test
{
    public IEnumerable<Test> Collection { get; } = new[]
    {
        new Test()
        {
            Prop = () =>
            {
                using(var x = Get())
                {
                    int i = 0;
                }
            }
        }
    };

    public Action Prop { get; set; }
    public static IDisposable Get() => throw new NotImplementedException();
}