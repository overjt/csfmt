using System;

class C
{
    void M()
    {
        using (var a = b, c = d)
        {
        }
    }
}