#define DEBUG
using System;

class Program
{
    void Method()
    {
#if DEBUG
        Console.WriteLine();
#endif
    }
}