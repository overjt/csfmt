using System;

class C
{
    static void M()
    {
        using (var obj = Dummy())
        {
#pragma warning disable CS0618, CS0612
#if !FOO
            LegacyMethod();
            // comment
#endif
#pragma warning restore CS0618, CS0612
        }
    }

    static IDisposable Dummy() => throw new NotImplementedException();

    [Obsolete]
    static void LegacyMethod() => throw new NotImplementedException();
}