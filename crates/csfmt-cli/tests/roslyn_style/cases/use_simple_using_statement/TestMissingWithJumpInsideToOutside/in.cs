using System;

class C
{
    void M()
    {
        label:
        using (var a = b)
        {
            goto label;
        }
    }
}