using System;

class C
{
    void Goo(IDisposable disposable)
    {
        using (var v = disposable)
        {
            Bar(1,
                2,
                3);
            Goo(1,
                2,
                3);
        }
    }
}