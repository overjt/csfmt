#define DEBUG
using System;

class Program
{
    void Method()
    {
#if DEBUG
        Console.WriteLine(0);
#else
        Console.WriteLine(1);
        Console.WriteLine(2);
#endif
    }
}