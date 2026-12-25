using System;

class C
{
    void M()
    {
        using (var a = b)
        { // Make sure that...
            Console.WriteLine(s.CanRead);
        } // ...all comments remain
    }
}