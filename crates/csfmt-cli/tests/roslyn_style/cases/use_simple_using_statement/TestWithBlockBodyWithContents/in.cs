using System;

class C
{
    void M()
    {
        using (var a = b)
        {
            Console.WriteLine(a);
        }
    }
}