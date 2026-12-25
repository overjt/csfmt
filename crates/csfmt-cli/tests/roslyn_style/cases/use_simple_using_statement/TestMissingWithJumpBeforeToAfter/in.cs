using System;

class C
{
    void M()
    {
        {
            goto label;
            using (var a = b)
            {
            }
        }
        label:;
    }
}