using System;

class C
{
    void M()
    {
        using (var a = b) { //comment
            Console.WriteLine(a);
        }
    }
}