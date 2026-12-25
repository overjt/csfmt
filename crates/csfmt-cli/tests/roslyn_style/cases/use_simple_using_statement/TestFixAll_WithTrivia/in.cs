using System;

class C
{
    void M()
    {
        using (var a = b)
        {
            using (var c = d)
            {
                Console.WriteLine(a);
                // comment1
            }
            // comment2
        }
    }
}