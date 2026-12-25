#define DEBUG
using System;

class Program
{
    void Method()
    {
        void Bar()
        {
#if DEBUG
            Console.WriteLine();
#endif
        }
    }
}