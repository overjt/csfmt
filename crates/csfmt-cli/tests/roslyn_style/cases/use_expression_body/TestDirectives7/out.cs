#define DEBUG
using System;

class Program
{
    void Method()
    {
#if DEBUG
#endif
        Console.WriteLine(0);
    }
}